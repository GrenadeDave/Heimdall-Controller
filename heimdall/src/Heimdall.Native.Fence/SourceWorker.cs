using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;
using Heimdall.Native.Destination;
using Heimdall.Native.Shared.Engine;

namespace Heimdall.Native.Fence
{
    /// <summary>A grid the tick must snapshot (GetObjectBuilder) for export.</summary>
    public sealed class SourceExportRequest
    {
        public string Key;

        /// <summary>
        /// <c>grid</c>, or <c>character</c> for an F2 parked-character transfer
        /// (only on an authority row whose kind is <c>player</c>).
        /// </summary>
        public string Subject = TransferPayload.SubjectGrid;

        /// <summary>The authority row's kind (grid, player, ship-with-players), as last read.</summary>
        public string Kind = "grid";

        /// <summary>The root grid, or the character (the proposal's source local entity).</summary>
        public long LocalEntity;

        /// <summary>Every member of the root's physical group, root first (null for a resolve request).</summary>
        public long[] Members;

        /// <summary>L1-13: the destination node, on a removal (for heimdall.backup.v1.departed).</summary>
        public string ToNode;

        /// <summary>
        /// L1-19: why a resolve found nothing to move (character-missing,
        /// character-dead, character-controlled, grid-missing), set by the tick.
        /// </summary>
        public string Reason;
    }

    /// <summary>The serialized export the engine side hands back to the worker.</summary>
    public sealed class SourceExport
    {
        public string Key;
        public byte[] Payload;
        public string StructureSha256;
        public string StructureScheme;
        public int Blocks;
        public string Detail;

        /// <summary>Every member's display name, in member order (for the SDK transfer event).</summary>
        public string[] GridNames;
    }

    public sealed class SourceOptions
    {
        public string Channel;
        public BridgeClient Client;
        public int PollMilliseconds = 500;

        /// <summary>Engage the write fence on one local grid. Must take effect before it returns.</summary>
        public Action<long> Engage;

        public Action<string, string[]> Report;
        public Action Flush;

        /// <summary>Release the write fence on one local grid (an abandoned attempt only).</summary>
        public Action<long> Release;

        /// <summary>Any thread: true while the engine is still writing a save. Null: never durable.</summary>
        public Func<bool> EngineSaving;

        public int DurableTimeoutSeconds = 600;
    }

    /// <summary>
    /// The source side of one transfer, off the game thread. Every file and
    /// network operation happens here; the tick only snapshots a grid, closes a
    /// grid and observes saves.
    ///
    /// Order, each step durable before the next:
    ///   propose (IntentRecorded) → fence record + engage the local write gate →
    ///   fence (SourceFenced) → snapshot on the tick, serialize and publish the
    ///   v2 envelope → wait for DestinationSaved → close the grid on the tick →
    ///   a save that began after the removal → durable cleanup receipt holding
    ///   the exact retire request → retire (SourceRetired).
    ///
    /// The gate is engaged before the Controller is told the source is fenced,
    /// and it is never released by this worker: the grid only leaves by removal.
    /// </summary>
    public sealed class SourceWorker : IDisposable
    {
        public const string RequestSchema = "heimdall.transfer.request.v2";
        public const string FenceSchema = "heimdall.source-fence.v1";
        public const string EnvelopeSchema = "heimdall.transfer.v2";
        public const string ReceiptSchema = "heimdall.source-cleanup-receipt.v1";
        public const string FenceFile = "fence.json";
        public const string ExportFile = "exported.json";
        public const string PayloadFile = "payload.pb";
        public const string OfferedFile = "offered.json";
        public const string ReceiptFile = "cleanup-receipt.json";
        public const string RetiredFile = "retired.json";
        public const string GenerationFile = "save-generation.json";

        private sealed class Transfer
        {
            public string Key;
            public string Subject = TransferPayload.SubjectGrid;
            public string Kind = "grid";
            public string RequestName;
            public string Directory;
            public WireProposal Proposal;
            public long LocalEntity;
            public long[] Members;
            public bool ResolveRequested;
            public bool ExportRequested;
            public bool RemovalRequested;
            public bool Removed;
            public bool Finished;
            public string LastPending;
            public Dictionary<string, object> PendingRetire;
            public string SaveWorld;
            public DateTime SaveBeganUtc;
            public DateTime SaveReportedUtc;
            public bool AwaitingDurable;
            public string LastDurableDetail;
            public bool Held;
            public bool Reresolve;

            /// <summary>L1-19: resolves in a row that found nothing to move.</summary>
            public int Unresolved;
        }

        /// <summary>L1-19: reasons that name something gone, not something busy.</summary>
        public static readonly string[] GoneReasons = { "character-missing", "character-dead", "grid-missing" };

        /// <summary>L1-19: every reason a resolve can hold for (all are Controller hold reasons).</summary>
        public static readonly string[] ResolveHoldReasons = { "character-missing", "character-dead", "character-controlled", "grid-missing", "group-unresolved" };

        /// <summary>
        /// L1-19: after how many unresolved tries the source stops and holds.
        /// Gone: 3 tries (about 1.5 s, room for a lookup race). Busy (a
        /// controlled character, or no reason): 20 tries (about 10 s).
        /// </summary>
        /// <summary>
        /// A new attempt starts from SourceOwns, or from SourceRetired when the
        /// grid's last transfer landed here (owner = this node): the round trip.
        /// </summary>
        public static bool ProposableFrom(string phase, string ownerNode, string sourceNode)
        {
            return phase == "SourceOwns" ||
                (phase == "SourceRetired" && !string.IsNullOrEmpty(ownerNode) && ownerNode == sourceNode);
        }

        public static bool ResolveGivesUp(int tries, string reason)
        {
            return tries >= (Array.IndexOf(GoneReasons, reason) >= 0 ? 3 : 20);
        }

        /// <summary>
        /// The transfer reached a terminal state on this node: publish the SDK
        /// `transfer` event once (COMMANDS.md section 13). Names come from the
        /// durable export record, so a restarted worker still has them.
        /// </summary>
        private void Terminal(Transfer transfer, string outcome, string detail)
        {
            var proposal = transfer.Proposal;
            var record = transfer.Directory == null ? null : ReadJson(Path.Combine(transfer.Directory, ExportFile));
            var fields = SdkEvents.Transfer(
                "Heimdall.Native.Fence",
                proposal == null ? transfer.Key : proposal.AttemptKey,
                SdkEvents.Outbound,
                proposal == null ? string.Empty : proposal.DestinationNode,
                outcome,
                transfer.Members ?? new[] { transfer.LocalEntity },
                record != null && record.ContainsKey("gridNames") ? SdkEvents.Strings(record["gridNames"]) : new string[0],
                new string[0],
                detail,
                SdkEvents.NowUnixMs());
            var result = SdkEvents.PublishOnce(transfer.Directory, fields);
            Report("source-sdk-event", "key", transfer.Key, "outcome", outcome, "result", result);
        }

        private readonly SourceOptions _options;
        private readonly ManualResetEvent _stop = new ManualResetEvent(false);
        private readonly object _gate = new object();
        private readonly Queue<SourceExportRequest> _exports = new Queue<SourceExportRequest>();
        private readonly Queue<SourceExportRequest> _resolves = new Queue<SourceExportRequest>();
        private readonly Queue<SourceExportRequest> _resolved = new Queue<SourceExportRequest>();
        private readonly Queue<SourceExportRequest> _rearms = new Queue<SourceExportRequest>();
        private HoldTracker _holds;
        private readonly Queue<SourceExport> _exported = new Queue<SourceExport>();
        private readonly Queue<SourceExportRequest> _removals = new Queue<SourceExportRequest>();
        private readonly Queue<string> _removed = new Queue<string>();
        private readonly Queue<KeyValuePair<string, KeyValuePair<string, DateTime>>> _saved =
            new Queue<KeyValuePair<string, KeyValuePair<string, DateTime>>>();
        private readonly Queue<Action> _work = new Queue<Action>();
        private readonly Dictionary<string, Transfer> _transfers = new Dictionary<string, Transfer>(StringComparer.Ordinal);
        private readonly HashSet<string> _seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        private Thread _thread;

        public SourceWorker(SourceOptions options)
        {
            _options = options;
            _holds = new HoldTracker(options.Client, "source", (name, pairs) => Report("source-" + name, pairs));
        }

        /// <summary>
        /// Game thread: a removal whose covering save must be observed again
        /// (the operator released or retried a save hold).
        /// </summary>
        public bool TryTakeRearm(out SourceExportRequest rearm)
        {
            lock (_gate)
            {
                rearm = _rearms.Count == 0 ? null : _rearms.Dequeue();
                return rearm != null;
            }
        }

        private void Hold(Transfer transfer, string reason, string detail)
        {
            transfer.Held = true;
            _holds.Raise(transfer.Proposal, reason, detail, transfer);
            Report("source-held", "key", transfer.Key, "reason", reason, "detail", detail ?? string.Empty);
        }

        private void ProcessHolds()
        {
            foreach (var resolved in _holds.Poll())
            {
                var transfer = resolved.Context as Transfer;
                if (transfer == null)
                {
                    continue;
                }

                transfer.Held = false;
                transfer.LastPending = null;
                if (Array.IndexOf(ResolveHoldReasons, resolved.Reason) >= 0)
                {
                    // L1-19: nothing was fenced. Abandon returns the row to the
                    // source and ends this request; anything else resolves again.
                    transfer.Unresolved = 0;
                    transfer.ResolveRequested = false;
                    if (resolved.Action == "abandon")
                    {
                        transfer.Finished = true;
                        Report("source-hold-abandon", "key", transfer.Key, "id", Number(resolved.Id), "reason", resolved.Reason);
                        Terminal(transfer, SdkEvents.Refused, resolved.Reason);
                        continue;
                    }
                }

                if (resolved.Action == "abandon")
                {
                    // Step sees SourceOwns and releases the fence.
                    Report("source-hold-abandon", "key", transfer.Key, "id", Number(resolved.Id));
                    continue;
                }

                switch (resolved.Reason)
                {
                    case "group-changed":
                        transfer.Reresolve = true;
                        transfer.ExportRequested = false;
                        break;
                    case "export-failed":
                        transfer.ExportRequested = false;
                        break;
                    case "source-save-contradicted":
                    case "source-save-uncertain":
                        lock (_gate)
                        {
                            _rearms.Enqueue(new SourceExportRequest { Key = transfer.Key, Subject = transfer.Subject, Kind = transfer.Kind, LocalEntity = transfer.LocalEntity, Members = transfer.Members });
                        }

                        break;
                }

                Report("source-hold-" + resolved.Action, "key", transfer.Key, "id", Number(resolved.Id), "reason", resolved.Reason);
            }
        }

        public string SourceRoot
        {
            get { return Path.Combine(_options.Channel, "source"); }
        }

        public void Start()
        {
            if (_thread != null)
            {
                return;
            }

            _thread = new Thread(Loop) { IsBackground = true, Name = "heimdall-source-io" };
            _thread.Start();
        }

        public void Dispose()
        {
            _stop.Set();
            if (_thread != null && !_thread.Join(5000))
            {
                Report("source-worker-stop-timeout");
            }

            Flush();
        }

        // --------------------------------------------------------------
        // Game-thread side: never blocks, never touches a file.
        // --------------------------------------------------------------

        public bool TryTakeExport(out SourceExportRequest request)
        {
            lock (_gate)
            {
                request = _exports.Count == 0 ? null : _exports.Dequeue();
                return request != null;
            }
        }

        /// <summary>Game thread: a root whose physical group must be resolved before fencing.</summary>
        public bool TryTakeResolve(out SourceExportRequest request)
        {
            lock (_gate)
            {
                request = _resolves.Count == 0 ? null : _resolves.Dequeue();
                return request != null;
            }
        }

        /// <summary>Game thread: the group of <c>Key</c>'s root, root first; null members if the root is missing.</summary>
        public void CompleteResolve(SourceExportRequest resolved)
        {
            lock (_gate)
            {
                _resolved.Enqueue(resolved);
            }
        }

        public bool TryTakeRemoval(out SourceExportRequest removal)
        {
            lock (_gate)
            {
                removal = _removals.Count == 0 ? null : _removals.Dequeue();
                return removal != null;
            }
        }

        /// <summary>Run <paramref name="action"/> on the worker thread (engine-side serialization).</summary>
        public void Post(Action action)
        {
            lock (_gate)
            {
                _work.Enqueue(action);
            }
        }

        /// <summary>Any thread: the export for <c>Key</c> is serialized.</summary>
        public void CompleteExport(SourceExport export)
        {
            lock (_gate)
            {
                _exported.Enqueue(export);
            }
        }

        /// <summary>Game thread: the grid of transfer <paramref name="key"/> was closed.</summary>
        public void ReportRemoved(string key)
        {
            lock (_gate)
            {
                _removed.Enqueue(key);
            }
        }

        /// <summary>Any thread: a save that began after the removal of <paramref name="key"/> completed.</summary>
        public void ReportSaved(string key, string worldDirectory, DateTime saveBeganUtc)
        {
            lock (_gate)
            {
                _saved.Enqueue(new KeyValuePair<string, KeyValuePair<string, DateTime>>(
                    key, new KeyValuePair<string, DateTime>(worldDirectory, saveBeganUtc)));
            }
        }

        /// <summary>
        /// Read every durable fence record under <paramref name="channel"/>. Init
        /// engages these before the first tick, so a restarted source is fenced
        /// before any player can write.
        /// </summary>
        public static List<long> DurableFences(string channel, Action<string, string[]> report)
        {
            var fences = new List<long>();
            var root = Path.Combine(channel ?? string.Empty, "source");
            if (string.IsNullOrEmpty(channel) || !System.IO.Directory.Exists(root))
            {
                return fences;
            }

            foreach (var directory in System.IO.Directory.GetDirectories(root))
            {
                var path = Path.Combine(directory, FenceFile);
                if (!File.Exists(path))
                {
                    continue;
                }

                string reason;
                var bytes = StagingFiles.ReadCapped(path, StagingFiles.MaxEnvelopeBytes, out reason);
                var data = bytes == null ? null : Parse(bytes);
                long entity;
                if (data == null || Field(data, "schema") != FenceSchema ||
                    !long.TryParse(Field(data, "localEntity"), NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out entity) ||
                    entity == 0)
                {
                    if (report != null)
                    {
                        report("source-fence-record-invalid", new[] { "path", path, "reason", reason ?? "malformed" });
                    }

                    continue;
                }

                fences.Add(entity);
                foreach (var member in Members(data))
                {
                    if (member != entity && !fences.Contains(member))
                    {
                        fences.Add(member);
                    }
                }
            }

            return fences;
        }

        // --------------------------------------------------------------
        // Worker thread
        // --------------------------------------------------------------

        private void Loop()
        {
            do
            {
                RunOnce();
            }
            while (!_stop.WaitOne(_options.PollMilliseconds));
        }

        /// <summary>One worker iteration. Public for deterministic offline tests.</summary>
        public void RunOnce()
        {
            try
            {
                RunWork();
                ScanRequests();
                DrainEvents();
                ProcessHolds();
                foreach (var transfer in new List<Transfer>(_transfers.Values))
                {
                    if (!transfer.Finished && !transfer.Held)
                    {
                        try
                        {
                            Step(transfer);
                        }
                        catch (Exception error)
                        {
                            Report("source-error", "key", transfer.Key, "reason", error.GetType().Name + ": " + error.Message);
                        }
                    }
                }
            }
            catch (Exception error)
            {
                Report("source-error", "reason", error.GetType().Name + ": " + error.Message);
            }
            finally
            {
                Flush();
            }
        }

        private void RunWork()
        {
            while (true)
            {
                Action action;
                lock (_gate)
                {
                    if (_work.Count == 0)
                    {
                        return;
                    }

                    action = _work.Dequeue();
                }

                try
                {
                    action();
                }
                catch (Exception error)
                {
                    Report("source-error", "reason", "work: " + error.GetType().Name + ": " + error.Message);
                }
            }
        }

        private void ScanRequests()
        {
            var inbox = Path.Combine(_options.Channel, "requests");
            if (!System.IO.Directory.Exists(inbox))
            {
                return;
            }

            var files = System.IO.Directory.GetFiles(inbox, "*.json");
            Array.Sort(files, StringComparer.OrdinalIgnoreCase);
            foreach (var file in files)
            {
                var name = Path.GetFileName(file);
                if (!_seen.Add(name))
                {
                    continue;
                }

                var transfer = Load(name, file);
                if (transfer == null)
                {
                    continue;
                }

                lock (_gate)
                {
                    if (_transfers.ContainsKey(transfer.Key))
                    {
                        Report("source-refused", "request", name, "reason", "duplicate-attempt", "key", transfer.Key);
                        continue;
                    }

                    _transfers[transfer.Key] = transfer;
                }

                Report(
                    "source-request",
                    "request", name,
                    "key", transfer.Key,
                    "attemptKey", transfer.Proposal.AttemptKey,
                    "grid", Number(transfer.LocalEntity),
                    "destination", transfer.Proposal.DestinationNode);
            }
        }

        private Transfer Load(string name, string path)
        {
            string reason;
            var bytes = StagingFiles.ReadCapped(path, StagingFiles.MaxEnvelopeBytes, out reason);
            if (bytes == null)
            {
                Refuse(name, "request-" + reason);
                return null;
            }

            var data = Parse(bytes);
            if (data == null || Field(data, "schema") != RequestSchema)
            {
                Refuse(name, "request-schema", "actual", data == null ? string.Empty : Field(data, "schema"));
                return null;
            }

            var credential = _options.Client.Credential;
            var destination = data.ContainsKey("destination") ? data["destination"] as Dictionary<string, object> : null;
            long entity;
            if (destination == null ||
                !long.TryParse(Field(data, "grid"), NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out entity) ||
                entity == 0)
            {
                Refuse(name, "request-fields");
                return null;
            }

            // F2: "subject" is optional; absent is a grid. A character request
            // only proceeds on an authority row whose kind is player (Step).
            var subject = data.ContainsKey("subject") ? Field(data, "subject") : TransferPayload.SubjectGrid;
            if (subject != TransferPayload.SubjectGrid && subject != TransferPayload.SubjectCharacter)
            {
                Refuse(name, "request-subject", "actual", subject);
                return null;
            }

            // The source half of the proposal is always this boot's enrolled
            // session: a request cannot name another source.
            var proposal = new WireProposal
            {
                Cluster = credential.Cluster,
                LogicalGrid = Field(data, "logicalGrid"),
                Origin = Field(data, "origin"),
                Sequence = Field(data, "sequence"),
                Attempt = Field(data, "attempt"),
                SourceNode = credential.Node,
                SourceWorld = credential.World,
                SourceSession = credential.Session,
                SourceLocalEntity = entity.ToString(CultureInfo.InvariantCulture),
                DestinationNode = Field(destination, "node"),
                DestinationWorld = Field(destination, "world"),
                DestinationSession = Field(destination, "session"),
                ExpectedEpoch = Field(data, "expectedEpoch")
            };
            if (!TransferWire.IsValid(proposal) || proposal.DestinationNode == proposal.SourceNode)
            {
                Refuse(name, "request-proposal");
                return null;
            }

            var key = TransferWire.RequestId("source-attempt", proposal.AttemptKey);
            var directory = Path.Combine(SourceRoot, key);
            var transfer = new Transfer
            {
                Key = key,
                Subject = subject,
                RequestName = name,
                Directory = directory,
                Proposal = proposal,
                LocalEntity = entity
            };

            // A restart resumes from the durable fence record, whose proposal
            // names the session that proposed. A later session never re-proposes.
            var fence = ReadJson(Path.Combine(directory, FenceFile));
            if (fence != null)
            {
                var recorded = TransferWire.ProposalFromWire(fence.ContainsKey("proposal") ? fence["proposal"] as Dictionary<string, object> : null);
                if (recorded == null || recorded.AttemptKey != proposal.AttemptKey)
                {
                    Refuse(name, "fence-record-mismatch");
                    return null;
                }

                transfer.Proposal = recorded;
                var members = Members(fence);
                transfer.Members = members.Count > 0 ? members.ToArray() : new[] { entity };
            }

            var receipt = ReadJson(Path.Combine(directory, ReceiptFile));
            if (receipt != null && receipt.ContainsKey("retire"))
            {
                transfer.PendingRetire = receipt["retire"] as Dictionary<string, object>;
                transfer.Removed = true;
            }

            transfer.Finished = File.Exists(Path.Combine(directory, RetiredFile));
            return transfer;
        }

        private void DrainEvents()
        {
            while (true)
            {
                SourceExportRequest resolvedGroup = null;
                lock (_gate)
                {
                    if (_resolved.Count > 0)
                    {
                        resolvedGroup = _resolved.Dequeue();
                    }
                }

                if (resolvedGroup != null)
                {
                    Transfer target;
                    if (_transfers.TryGetValue(resolvedGroup.Key, out target))
                    {
                        target.ResolveRequested = false;
                        if (resolvedGroup.Members == null || resolvedGroup.Members.Length == 0 || resolvedGroup.Members[0] != target.LocalEntity)
                        {
                            // L1-19: logged once, retried a bounded number of
                            // times, then refused with a hold the owner sees
                            // (abandon ends the attempt; retry resolves again).
                            var reason = string.IsNullOrEmpty(resolvedGroup.Reason) ? "group-unresolved" : resolvedGroup.Reason;
                            target.Unresolved++;
                            if (target.Unresolved == 1)
                            {
                                Report("source-group-unresolved", "key", target.Key, "grid", Number(target.LocalEntity), "reason", reason);
                            }

                            if (ResolveGivesUp(target.Unresolved, reason) && !target.Held)
                            {
                                Report("source-refused", "key", target.Key, "reason", reason, "tries", target.Unresolved.ToString(System.Globalization.CultureInfo.InvariantCulture));
                                Hold(target, reason, (target.Subject == TransferPayload.SubjectCharacter ? "character " : "grid ") + Number(target.LocalEntity) + ": " + reason);
                            }
                        }
                        else if (target.Reresolve)
                        {
                            RefenceGroup(target, resolvedGroup.Members);
                        }
                        else
                        {
                            target.Members = resolvedGroup.Members;
                            Report("source-group", "key", target.Key, "members", Join(target.Members));
                        }
                    }

                    continue;
                }

                SourceExport export = null;
                string removed = null;
                string saved = null;
                var savedAt = new KeyValuePair<string, DateTime>(null, DateTime.MinValue);
                lock (_gate)
                {
                    if (_exported.Count > 0)
                    {
                        export = _exported.Dequeue();
                    }
                    else if (_removed.Count > 0)
                    {
                        removed = _removed.Dequeue();
                    }
                    else if (_saved.Count > 0)
                    {
                        var item = _saved.Dequeue();
                        saved = item.Key;
                        savedAt = item.Value;
                    }
                }

                if (export == null && removed == null && saved == null)
                {
                    break;
                }

                Transfer transfer;
                var key = export != null ? export.Key : removed ?? saved;
                if (!_transfers.TryGetValue(key, out transfer))
                {
                    continue;
                }

                if (export != null)
                {
                    Publish(transfer, export);
                }
                else if (removed != null)
                {
                    transfer.Removed = true;
                    Report("source-removed", "key", key, "grid", Number(transfer.LocalEntity));
                }
                else if (transfer.Removed && transfer.PendingRetire == null)
                {
                    transfer.AwaitingDurable = true;
                    transfer.SaveWorld = savedAt.Key;
                    transfer.SaveBeganUtc = savedAt.Value;
                    transfer.SaveReportedUtc = DateTime.UtcNow;
                }
            }

            foreach (var transfer in _transfers.Values)
            {
                if (transfer.AwaitingDurable)
                {
                    CheckDurable(transfer);
                }
            }
        }

        /// <summary>
        /// The removal counts only once a save that began after it is on disk:
        /// the engine reports no save in progress and the world file written
        /// after the save began no longer contains the source grid.
        /// </summary>
        private void CheckDurable(Transfer transfer)
        {
            string detail;
            SaveDurability state;
            if (_options.EngineSaving == null)
            {
                state = SaveDurability.NotYet;
                detail = "engine-save-state-unobservable";
            }
            else
            {
                state = SaveEvidence.Check(transfer.SaveWorld, transfer.Members ?? new[] { transfer.LocalEntity }, false, transfer.SaveBeganUtc, _options.EngineSaving(), out detail);
            }

            var waited = (DateTime.UtcNow - transfer.SaveReportedUtc).TotalMilliseconds;
            if (state == SaveDurability.Durable)
            {
                transfer.AwaitingDurable = false;
                Report("source-save-durable", "key", transfer.Key, "waitedMs", ((long)waited).ToString(CultureInfo.InvariantCulture), "detail", detail);
                WriteReceipt(transfer);
            }
            else if (state == SaveDurability.Contradicted || waited > _options.DurableTimeoutSeconds * 1000.0)
            {
                // The grid is still in the saved world (or durability never
                // showed): no receipt. The next covering save is tried again.
                transfer.AwaitingDurable = false;
                Report(state == SaveDurability.Contradicted ? "source-save-contradicted" : "source-save-uncertain", "key", transfer.Key, "detail", detail);
                _holds.Raise(transfer.Proposal, state == SaveDurability.Contradicted ? "source-save-contradicted" : "source-save-uncertain", detail, transfer);
            }
            else if (transfer.LastDurableDetail != detail)
            {
                transfer.LastDurableDetail = detail;
                Report("source-save-waiting", "key", transfer.Key, "detail", detail);
            }
        }

        private void Step(Transfer transfer)
        {
            var proposal = transfer.Proposal;
            var path = "/v1/authority/" + proposal.LogicalGrid;
            var read = _options.Client.Get(path);
            string phase;
            long revision;
            if (read.Outcome == BridgeOutcome.Refused && read.Status == 404)
            {
                Pending(transfer, "not-registered");
                return;
            }

            if (read.Outcome == BridgeOutcome.Refused && (read.Status == 401 || read.Status == 403))
            {
                transfer.Finished = true;
                Report("source-refused", "key", transfer.Key, "reason", "authority-forbidden", "status", Number(read.Status));
                Terminal(transfer, SdkEvents.Refused, "authority-forbidden");
                return;
            }

            if (read.Outcome != BridgeOutcome.Accepted || read.Json == null ||
                !long.TryParse(read.Field("revision"), NumberStyles.None, CultureInfo.InvariantCulture, out revision))
            {
                Pending(transfer, "authority-unavailable");
                return;
            }

            phase = read.Field("phase");
            var fenced = File.Exists(Path.Combine(transfer.Directory, FenceFile));

            // F2 gate: a character moves only on a player row, and a player row
            // only moves a character. The Controller sets kind only with
            // --player-transfer, so F2 stays off end to end without the flag.
            // An older Controller reports no kind: that is a grid row.
            var kind = string.IsNullOrEmpty(read.Field("kind")) ? "grid" : read.Field("kind");
            transfer.Kind = kind;
            var wantsPlayer = transfer.Subject == TransferPayload.SubjectCharacter;
            if (wantsPlayer != (kind == "player") && !fenced)
            {
                transfer.Finished = true;
                Report("source-refused", "key", transfer.Key, "reason", "subject-kind", "subject", transfer.Subject, "kind", kind);
                Terminal(transfer, SdkEvents.Refused, "subject-kind:" + transfer.Subject + "/" + kind);
                return;
            }
            if (!fenced)
            {
                // A grid that arrived here earlier sits at SourceRetired with
                // this node as owner; the authority begins a new attempt from
                // either settled phase (Transition::begin).
                if (ProposableFrom(phase, read.Field("owner_node"), proposal.SourceNode))
                {
                    Command(transfer, "propose", revision, TransferWire.ProposalOnly(proposal));
                    return;
                }

                if (phase == "IntentRecorded")
                {
                    if (transfer.Members == null)
                    {
                        if (!transfer.ResolveRequested)
                        {
                            transfer.ResolveRequested = true;
                            lock (_gate)
                            {
                                _resolves.Enqueue(new SourceExportRequest { Key = transfer.Key, Subject = transfer.Subject, Kind = transfer.Kind, LocalEntity = transfer.LocalEntity });
                            }
                        }

                        Pending(transfer, "resolving-group");
                        return;
                    }

                    EngageFence(transfer);
                    return;
                }

                transfer.Finished = true;
                Report("source-refused", "key", transfer.Key, "reason", "fence-record-missing", "phase", phase);
                Terminal(transfer, SdkEvents.Refused, "fence-record-missing:" + phase);
                return;
            }

            // Idempotent; also covers a worker that resumed from disk.
            foreach (var member in transfer.Members ?? new[] { transfer.LocalEntity })
            {
                _options.Engage(member);
            }
            switch (phase)
            {
                case "SourceOwns":
                    // Only an operator abandon returns a fenced grid here.
                    if (read.Field("owner_node") == proposal.SourceNode)
                    {
                        Abandoned(transfer);
                        return;
                    }

                    Pending(transfer, "phase:SourceOwns");
                    return;
                case "IntentRecorded":
                    Command(transfer, "fence", revision, TransferWire.ProposalOnly(proposal));
                    return;
                case "SourceFenced":
                    if (transfer.Reresolve)
                    {
                        if (!transfer.ResolveRequested)
                        {
                            transfer.ResolveRequested = true;
                            lock (_gate)
                            {
                                _resolves.Enqueue(new SourceExportRequest { Key = transfer.Key, Subject = transfer.Subject, Kind = transfer.Kind, LocalEntity = transfer.LocalEntity });
                            }
                        }

                        Pending(transfer, "re-resolving-group");
                        return;
                    }

                    if (!File.Exists(Path.Combine(transfer.Directory, ExportFile)))
                    {
                        RequestExport(transfer);
                        return;
                    }

                    if (!File.Exists(Path.Combine(transfer.Directory, OfferedFile)))
                    {
                        PostOffer(transfer, revision);
                        return;
                    }

                    Pending(transfer, "destination:" + phase);
                    return;
                case "DestinationStaged":
                case "DestinationGranted":
                case "ActivationStarted":
                    if (!File.Exists(Path.Combine(transfer.Directory, ExportFile)))
                    {
                        RequestExport(transfer);
                        return;
                    }

                    Pending(transfer, "destination:" + phase);
                    return;
                case "DestinationSaved":
                    if (transfer.PendingRetire != null)
                    {
                        PostRetire(transfer);
                        return;
                    }

                    if (!transfer.Removed && !transfer.RemovalRequested)
                    {
                        transfer.RemovalRequested = true;
                        var checkpoint = read.Field("cleanupCheckpointSha256");
                        if (!TransferWire.IsHex(checkpoint, 64))
                        {
                            transfer.RemovalRequested = false;
                            Pending(transfer, "checkpoint-unavailable");
                            return;
                        }

                        lock (_gate)
                        {
                            _removals.Enqueue(new SourceExportRequest { Key = transfer.Key, Subject = transfer.Subject, Kind = transfer.Kind, LocalEntity = transfer.LocalEntity, Members = transfer.Members, ToNode = transfer.Proposal == null ? null : transfer.Proposal.DestinationNode });
                        }

                        Report("source-removal-requested", "key", transfer.Key, "grid", Number(transfer.LocalEntity), "revision", Number(revision));
                    }

                    _checkpoints[transfer.Key] = new KeyValuePair<string, long>(read.Field("cleanupCheckpointSha256"), revision);
                    Pending(transfer, transfer.Removed ? "awaiting-save-after-removal" : "awaiting-removal");
                    return;
                case "SourceRetired":
                    if (transfer.PendingRetire != null)
                    {
                        // Our retire committed and the marker was lost: re-send
                        // to record the definitive answer (it replays).
                        PostRetire(transfer);
                        return;
                    }

                    transfer.Finished = true;
                    Report("source-refused", "key", transfer.Key, "reason", "retired-without-receipt");
                    Terminal(transfer, SdkEvents.Committed, "retired-without-receipt");
                    return;
                default:
                    Pending(transfer, "phase:" + phase);
                    return;
            }
        }

        private readonly Dictionary<string, KeyValuePair<string, long>> _checkpoints =
            new Dictionary<string, KeyValuePair<string, long>>(StringComparer.Ordinal);

        private void Command(Transfer transfer, string kind, long revision, Dictionary<string, object> body)
        {
            var credential = _options.Client.Credential;
            var requestId = TransferWire.RequestId(kind, transfer.Proposal.AttemptKey, credential.Session);
            var result = _options.Client.Post(
                "/v1/authority/" + transfer.Proposal.LogicalGrid + "/commands",
                TransferWire.Request(requestId, revision, kind, body));
            if (result.Outcome == BridgeOutcome.Uncertain)
            {
                Pending(transfer, kind + "-uncertain");
                return;
            }

            if (result.Outcome == BridgeOutcome.Refused)
            {
                // A stale revision means another step moved the row; re-read.
                if (result.Field("error") == "stale-revision")
                {
                    Pending(transfer, kind + "-stale");
                    return;
                }

                transfer.Finished = true;
                Report("source-refused", "key", transfer.Key, "reason", kind + "-refused", "error", result.Field("error"), "status", Number(result.Status));
                Terminal(transfer, SdkEvents.Refused, kind + "-refused:" + result.Field("error"));
                return;
            }

            Report(
                "source-" + kind,
                "key", transfer.Key,
                "requestId", requestId,
                "revision", result.Field("revision"),
                "replayedRequest", result.Field("replayedRequest"));
        }

        /// <summary>
        /// Operator retry after group-changed: the group is resolved again and
        /// every member, old and new, is fenced and recorded before the next
        /// snapshot. Members never leave the record before the attempt ends.
        /// </summary>
        private void RefenceGroup(Transfer transfer, long[] members)
        {
            var union = new List<long>(transfer.Members ?? new long[0]);
            foreach (var member in members)
            {
                if (!union.Contains(member))
                {
                    union.Add(member);
                }
            }

            var path = Path.Combine(transfer.Directory, FenceFile);
            var record = ReadJson(path) ?? new Dictionary<string, object>();
            record["members"] = Array.ConvertAll(union.ToArray(), Number);
            record["refencedUtc"] = DateTime.UtcNow.ToString("o", CultureInfo.InvariantCulture);
            StagingFiles.PublishReplace(path, new JavaScriptSerializer().Serialize(record));
            foreach (var member in union)
            {
                _options.Engage(member);
            }

            // The export covers the group as it is now; fenced former members
            // stay fenced until the attempt ends.
            transfer.Members = members;
            transfer.Reresolve = false;
            Report("source-group-refenced", "key", transfer.Key, "members", Join(members), "fenced", Join(union.ToArray()));
        }

        /// <summary>
        /// The operator abandoned the attempt before the grant: the grid is back
        /// at SourceOwns with this node as owner. Release every fenced member
        /// and keep the record aside as evidence.
        /// </summary>
        private void Abandoned(Transfer transfer)
        {
            var path = Path.Combine(transfer.Directory, FenceFile);
            var record = ReadJson(path);
            var fenced = Members(record);
            if (fenced.Count == 0)
            {
                fenced.Add(transfer.LocalEntity);
            }

            if (_options.Release != null)
            {
                foreach (var member in fenced)
                {
                    _options.Release(member);
                }
            }

            var aside = Path.Combine(transfer.Directory, "fence.abandoned.json");
            if (File.Exists(aside))
            {
                File.Delete(aside);
            }

            File.Move(path, aside);
            transfer.Finished = true;
            Report("source-abandoned", "key", transfer.Key, "released", string.Join(",", fenced.ConvertAll<string>(Number).ToArray()));
            Terminal(transfer, SdkEvents.Aborted, "operator-abandon");
        }

        private void EngageFence(Transfer transfer)
        {
            System.IO.Directory.CreateDirectory(transfer.Directory);
            var record = new Dictionary<string, object>
            {
                { "schema", FenceSchema },
                { "attemptKey", transfer.Proposal.AttemptKey },
                { "logicalGrid", transfer.Proposal.LogicalGrid },
                { "localEntity", Number(transfer.LocalEntity) },
                { "members", Array.ConvertAll(transfer.Members, Number) },
                { "proposal", transfer.Proposal.ToWire() },
                { "recordedUtc", DateTime.UtcNow.ToString("o", CultureInfo.InvariantCulture) }
            };

            // Durable before the gate, and the gate before `fence`: a restart
            // re-engages from this record before the first tick.
            var path = Path.Combine(transfer.Directory, FenceFile);
            if (!StagingFiles.PublishExclusive(path, new JavaScriptSerializer().Serialize(record)) && !File.Exists(path))
            {
                Pending(transfer, "fence-record-write");
                return;
            }

            foreach (var member in transfer.Members)
            {
                _options.Engage(member);
            }

            Report("source-fence-engaged", "key", transfer.Key, "grid", Number(transfer.LocalEntity), "members", Join(transfer.Members), "path", path);
        }

        private void RequestExport(Transfer transfer)
        {
            if (transfer.ExportRequested)
            {
                Pending(transfer, "awaiting-export");
                return;
            }

            transfer.ExportRequested = true;
            lock (_gate)
            {
                _exports.Enqueue(new SourceExportRequest { Key = transfer.Key, Subject = transfer.Subject, Kind = transfer.Kind, LocalEntity = transfer.LocalEntity, Members = transfer.Members });
            }

            Report("source-export-requested", "key", transfer.Key, "grid", Number(transfer.LocalEntity));
        }

        private void Publish(Transfer transfer, SourceExport export)
        {
            if (export.Payload == null || export.Payload.Length == 0 || export.Payload.Length > StagingFiles.MaxPayloadBytes ||
                !TransferWire.IsHex(export.StructureSha256, 64) || export.Blocks <= 0)
            {
                // The snapshot failed; the fence stays and an operator reviews.
                var detail = export.Detail ?? string.Empty;
                Report("source-refused", "key", transfer.Key, "reason", "export-failed", "detail", detail);
                Hold(transfer, detail.StartsWith("group-changed", StringComparison.Ordinal) ? "group-changed" : "export-failed", detail);
                return;
            }

            // The bytes stay with the transfer: a restart re-offers exactly these,
            // never a second snapshot. The Controller carries them on (slice D).
            System.IO.Directory.CreateDirectory(transfer.Directory);
            var digest = Sha256Hex(export.Payload);
            var payloadPath = Path.Combine(transfer.Directory, PayloadFile);
            var staging = payloadPath + ".part";
            File.WriteAllBytes(staging, export.Payload);
            StagingFiles.PublishFile(staging, payloadPath);
            StagingFiles.PublishReplace(
                Path.Combine(transfer.Directory, ExportFile),
                new JavaScriptSerializer().Serialize(new Dictionary<string, object>
                {
                    { "payload", PayloadFile },
                    { "payloadSha256", digest },
                    { "structureSha256", export.StructureSha256 },
                    { "structureScheme", export.StructureScheme ?? string.Empty },
                    { "blocks", export.Blocks },
                    { "gridNames", export.GridNames ?? new string[0] }
                }));
            Report(
                "source-exported",
                "key", transfer.Key,
                "payloadSha256", digest,
                "bytes", Number(export.Payload.LongLength),
                "structureSha256", export.StructureSha256,
                "blocks", Number(export.Blocks),
                "detail", export.Detail ?? string.Empty);
        }

        /// <summary>
        /// Hand the exact exported bytes to the Controller while fenced. The
        /// request is deterministic, so a lost reply or a restart replays.
        /// </summary>
        private void PostOffer(Transfer transfer, long revision)
        {
            var record = ReadJson(Path.Combine(transfer.Directory, ExportFile));
            string reason;
            var payload = StagingFiles.ReadCapped(Path.Combine(transfer.Directory, PayloadFile), StagingFiles.MaxPayloadBytes, out reason);
            var digest = payload == null ? string.Empty : Sha256Hex(payload);
            if (record == null || payload == null || digest != Field(record, "payloadSha256"))
            {
                transfer.Finished = true;
                Report("source-refused", "key", transfer.Key, "reason", "export-record-unusable", "detail", reason ?? "digest");
                Terminal(transfer, SdkEvents.Aborted, "export-record-unusable:" + (reason ?? "digest"));
                return;
            }

            var proposal = transfer.Proposal;
            var requestId = TransferWire.RequestId("offer", proposal.AttemptKey, proposal.SourceSession, digest);
            var body = TransferWire.Stage(proposal, digest, Field(record, "structureSha256"), TransferWire.Hex(payload));
            var result = _options.Client.Post(
                "/v1/authority/" + proposal.LogicalGrid + "/commands",
                TransferWire.Request(requestId, revision, "offer", body));
            if (result.Outcome == BridgeOutcome.Uncertain)
            {
                Pending(transfer, "offer-uncertain");
                return;
            }

            if (result.Outcome == BridgeOutcome.Refused)
            {
                if (result.Field("error") == "stale-revision")
                {
                    Pending(transfer, "offer-stale");
                    return;
                }

                Report("source-refused", "key", transfer.Key, "reason", "offer-refused", "error", result.Field("error"), "status", Number(result.Status));
                Hold(transfer, "offer-refused", result.Field("error"));
                return;
            }

            StagingFiles.PublishReplace(
                Path.Combine(transfer.Directory, OfferedFile),
                new JavaScriptSerializer().Serialize(new Dictionary<string, object>
                {
                    { "requestId", requestId },
                    { "revision", result.Field("revision") },
                    { "replayedRequest", result.Field("replayedRequest") }
                }));
            Report(
                "source-offered",
                "key", transfer.Key,
                "requestId", requestId,
                "bytes", Number(payload.LongLength),
                "revision", result.Field("revision"),
                "replayedRequest", result.Field("replayedRequest"));
        }

        /// <summary>
        /// Durable first: the receipt with the exact retire request is on disk
        /// before anything is sent, so a lost reply or a restart re-sends the same
        /// bytes (from a successor session if this boot ended).
        /// </summary>
        private void WriteReceipt(Transfer transfer)
        {
            KeyValuePair<string, long> checkpoint;
            if (!transfer.Removed || transfer.PendingRetire != null || !_checkpoints.TryGetValue(transfer.Key, out checkpoint))
            {
                Report("source-save-ignored", "key", transfer.Key, "removed", transfer.Removed ? "true" : "false");
                return;
            }

            var generation = NextSaveGeneration();
            var proposal = transfer.Proposal;
            var requestId = TransferWire.RequestId(
                "retire",
                proposal.AttemptKey,
                proposal.SourceSession,
                proposal.SourceLocalEntity,
                generation,
                checkpoint.Key);
            var retire = TransferWire.Request(
                requestId,
                checkpoint.Value,
                "retire",
                TransferWire.Retire(
                    proposal,
                    TransferWire.Replica(proposal.SourceNode, proposal.SourceWorld, proposal.SourceSession, proposal.SourceLocalEntity),
                    generation,
                    checkpoint.Key));
            var receipt = new Dictionary<string, object>
            {
                { "schema", ReceiptSchema },
                { "attemptKey", proposal.AttemptKey },
                { "localEntity", proposal.SourceLocalEntity },
                { "saveGeneration", generation },
                { "checkpointSha256", checkpoint.Key },
                { "recordedUtc", DateTime.UtcNow.ToString("o", CultureInfo.InvariantCulture) },
                { "retire", retire }
            };
            var path = Path.Combine(transfer.Directory, ReceiptFile);
            if (!StagingFiles.PublishExclusive(path, new JavaScriptSerializer().Serialize(receipt)))
            {
                Report("source-save-ignored", "key", transfer.Key, "reason", "receipt-exists");
                return;
            }

            transfer.PendingRetire = retire;
            Report("source-cleanup-receipt", "key", transfer.Key, "saveGeneration", generation, "requestId", requestId, "path", path);
            PostRetire(transfer);
        }

        private void PostRetire(Transfer transfer)
        {
            var requestId = Field(transfer.PendingRetire, "requestId");
            var result = _options.Client.Post("/v1/authority/" + transfer.Proposal.LogicalGrid + "/commands", transfer.PendingRetire);
            if (result.Outcome == BridgeOutcome.Uncertain)
            {
                Report("source-retire-uncertain", "key", transfer.Key, "requestId", requestId, "status", Number(result.Status));
                return;
            }

            transfer.Finished = true;
            StagingFiles.PublishReplace(
                Path.Combine(transfer.Directory, RetiredFile),
                new JavaScriptSerializer().Serialize(new Dictionary<string, object>
                {
                    { "requestId", requestId },
                    { "status", result.Status },
                    { "outcome", result.Outcome.ToString() },
                    { "revision", result.Field("revision") },
                    { "replayedRequest", result.Field("replayedRequest") },
                    { "error", result.Field("error") }
                }));
            Report(
                result.Outcome == BridgeOutcome.Accepted ? "source-retired" : "source-retire-refused",
                "key", transfer.Key,
                "requestId", requestId,
                "status", Number(result.Status),
                "revision", result.Field("revision"),
                "replayedRequest", result.Field("replayedRequest"),
                "error", result.Field("error"));

            // DestinationSaved is the commit point: the grid is durable there and
            // closed here. A refused retire is an anomaly in the cleanup record,
            // not an undone transfer.
            Terminal(
                transfer,
                SdkEvents.Committed,
                result.Outcome == BridgeOutcome.Accepted ? "retired" : "retire-refused:" + result.Field("error"));
        }

        private string NextSaveGeneration()
        {
            System.IO.Directory.CreateDirectory(SourceRoot);
            var path = Path.Combine(SourceRoot, GenerationFile);
            ulong current = 0;
            var data = ReadJson(path);
            if (data != null)
            {
                ulong.TryParse(Field(data, "generation"), NumberStyles.None, CultureInfo.InvariantCulture, out current);
            }

            var next = (current + 1).ToString(CultureInfo.InvariantCulture);
            StagingFiles.PublishReplace(path, new JavaScriptSerializer().Serialize(new Dictionary<string, object> { { "generation", next } }));
            return next;
        }

        private void Pending(Transfer transfer, string reason)
        {
            // Report each distinct wait once, not every loop.
            if (transfer.LastPending == reason)
            {
                return;
            }

            transfer.LastPending = reason;
            Report("source-pending", "key", transfer.Key, "reason", reason);
        }

        private void Refuse(string name, string reason, params string[] pairs)
        {
            var all = new List<string> { "request", name, "reason", reason };
            all.AddRange(pairs);
            Report("source-refused", all.ToArray());
        }

        private void Report(string eventName, params string[] pairs)
        {
            if (_options.Report != null)
            {
                _options.Report(eventName, pairs);
            }
        }

        private void Flush()
        {
            if (_options.Flush != null)
            {
                _options.Flush();
            }
        }

        /// <summary>The "members" array of a fence record (decimal strings).</summary>
        private static List<long> Members(Dictionary<string, object> record)
        {
            var members = new List<long>();
            object value;
            if (record == null || !record.TryGetValue("members", out value) || !(value is System.Collections.IEnumerable) || value is string)
            {
                return members;
            }

            foreach (var item in (System.Collections.IEnumerable)value)
            {
                long id;
                if (item != null && long.TryParse(Convert.ToString(item, CultureInfo.InvariantCulture), NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out id) && id != 0)
                {
                    members.Add(id);
                }
            }

            return members;
        }

        private static Dictionary<string, object> ReadJson(string path)
        {
            if (!File.Exists(path))
            {
                return null;
            }

            string reason;
            var bytes = StagingFiles.ReadCapped(path, StagingFiles.MaxEnvelopeBytes, out reason);
            return bytes == null ? null : Parse(bytes);
        }

        private static Dictionary<string, object> Parse(byte[] bytes)
        {
            try
            {
                return new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(new UTF8Encoding(false, true).GetString(bytes));
            }
            catch (Exception)
            {
                return null;
            }
        }

        private static string Field(Dictionary<string, object> data, string key)
        {
            object value;
            return data != null && data.TryGetValue(key, out value) && value != null
                ? Convert.ToString(value, CultureInfo.InvariantCulture)
                : string.Empty;
        }

        private static string Number(long value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }

        private static string Join(long[] values)
        {
            return values == null ? string.Empty : string.Join(",", Array.ConvertAll(values, Number));
        }

        public static string Sha256Hex(byte[] content)
        {
            using (var sha = System.Security.Cryptography.SHA256.Create())
            {
                return TransferWire.Hex(sha.ComputeHash(content));
            }
        }
    }
}

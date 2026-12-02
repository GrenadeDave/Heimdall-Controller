using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;
using Heimdall.Native.Shared.Engine;

namespace Heimdall.Native.Destination
{
    /// <summary>A verified, authorized, claimed payload waiting for the game thread to spawn it.</summary>
    public sealed class ReadyActivation
    {
        public string Envelope;
        public string EnvelopeRequestId;
        public byte[] Payload;
        public string PayloadSha256;
        public string StructuralSha256;
        public int DeclaredBlocks;

        /// <summary>The structure digest scheme; empty for a legacy v1 envelope.</summary>
        public string StructureScheme;

        /// <summary>The source's owner map (identity to world-independent key), set on the tick.</summary>
        public Dictionary<long, string> Owners;

        /// <summary>The committed proposal (bridge mode), or null (legacy grant-file mode).</summary>
        public WireProposal Proposal;

        /// <summary>The authority revision at ActivationStarted: the acknowledge's expected revision.</summary>
        public string GrantRevision;

        /// <summary>Every grid's display name, set on the tick (for the SDK transfer event).</summary>
        public string[] GridNames;

        /// <summary><c>grid</c> or <c>character</c> (F2), from the payload header; checked against the row's kind.</summary>
        public string Subject = TransferPayload.SubjectGrid;

        /// <summary>F3: the arrival the auto-grant reserved (metres), or null (spawn at the source position).</summary>
        public double[] Arrival;
    }

    public sealed class DestinationOptions
    {
        public string Channel;
        public string AttemptKey;
        public string LogicalGrid;
        public string Node;

        /// <summary>Legacy F16 grant file; used only when <see cref="Client"/> is null.</summary>
        public string LegacyGrantPath;

        /// <summary>The Controller channel. Null selects legacy file mode.</summary>
        public BridgeClient Client;

        public long RequestGrid;
        public int PollMilliseconds = 500;
        public int MaxReady = 2;

        /// <summary>Report sink: event name plus key/value pairs. Called from the worker thread.</summary>
        public Action<string, string[]> Report;

        /// <summary>Called at the end of every loop on the worker thread (flushes the report queue).</summary>
        public Action Flush;

        /// <summary>
        /// Lab fault for the acceptance case: <c>ack-reply-lost</c> posts the
        /// acknowledge, discards the answer, writes no marker and sends nothing
        /// more, as if the reply was lost and the process then died.
        /// </summary>
        public string Fault;

        /// <summary>
        /// Any thread: true while the engine is still writing a save. Null means
        /// the state cannot be observed, and no receipt is ever written.
        /// </summary>
        public Func<bool> EngineSaving;

        /// <summary>How long a completed save may take to become durable before it is reported uncertain.</summary>
        public int DurableTimeoutSeconds = 600;

        /// <summary>F3 (HEIMDALL_DEST_AUTO_GRANT=1): ask for a policy grant at DestinationStaged.</summary>
        public bool AutoGrant;

        /// <summary>L1-19: the loaded world's folder (MySession.CurrentPath), or null when unknown.</summary>
        public string WorldDirectory;
    }

    /// <summary>
    /// Owns every file and network operation of the destination plugin, on one
    /// background thread. The game tick only takes <see cref="ReadyActivation"/>
    /// items and reports spawns and saves back; it never blocks on this worker.
    ///
    /// Order for one envelope (bridge mode):
    /// read + verify bytes → read grant → `activate` (deterministic requestId) →
    /// read grant again and validate it against this session → durable claim →
    /// hand to the tick. After a save that began after the spawn: durable save
    /// receipt → `acknowledge` (deterministic requestId), retried until a
    /// definitive answer, also after a restart.
    /// </summary>
    public sealed class DestinationWorker : IDisposable
    {
        public const string ReceiptSchema = "heimdall.destination-save-receipt.v1";
        public const string ReceiptFile = "save-receipt.json";
        public const string AcknowledgedFile = "save-receipt.acknowledged.json";

        /// <summary>
        /// L1-21a: the Controller refused the save acknowledgement for good. The
        /// marker keeps the refusal across a restart, so the hold is raised
        /// again and the ack is never resent until the owner says so.
        /// </summary>
        public const string AckRefusedFile = "save-receipt.ack-refused.json";

        /// <summary>The hold reason for a refused save acknowledgement.</summary>
        public const string ReasonAckRefused = "ack-refused";
        public const string GenerationFile = "save-generation.json";

        public const string ReasonGrantSession = "grant-destination-session";
        public const string ReasonGrantUnavailable = "grant-unavailable";
        public const string ReasonGrantForbidden = "grant-forbidden";
        public const string ReasonGrantNotReady = "grant-not-ready";
        public const string ReasonActivateRefused = "activate-refused";
        public const string ReasonActivateUncertain = "activate-uncertain";
        public const string ReasonStageRefused = "stage-refused";
        public const string ReasonStageUncertain = "stage-uncertain";
        public const string ReasonAlreadySaved = "already-saved";
        public const string FaultAckReplyLost = "ack-reply-lost";

        /// <summary>Lab fault: write the durable receipt, then never send the acknowledge (a crash before it lands).</summary>
        public const string FaultAckNotSent = "ack-not-sent";
        public const string EnvelopeV2 = "heimdall.transfer.v2";

        private readonly DestinationOptions _options;
        private readonly ActivationClaimStore _claims;
        private readonly ManualResetEvent _stop = new ManualResetEvent(false);
        private readonly object _gate = new object();
        private readonly Queue<ReadyActivation> _ready = new Queue<ReadyActivation>();
        private sealed class PendingSave
        {
            public ReadyActivation Ready;
            public long EntityId;
            public long[] EntityIds;
            public string WorldDirectory;
            public DateTime BeganUtc;
            public DateTime ReportedUtc;
            public string LastDetail;
        }

        private readonly Queue<PendingSave> _saved = new Queue<PendingSave>();
        private readonly List<PendingSave> _awaitingDurable = new List<PendingSave>();
        private readonly HashSet<string> _done = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        private readonly Dictionary<string, string> _pendingReported = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        private Thread _thread;
        private bool _requestWritten;
        private Dictionary<string, object> _pendingAcknowledge;
        private bool _acknowledgeFinished;
        // L1-21a: finished only counts as acknowledged when the Controller accepted it.
        private bool _acknowledgeAccepted;
        private bool _ackRefused;
        private bool _ackHoldRaised;
        private string _ackRefusedDetail = string.Empty;
        private int _ackTries;
        private bool _faulted;
        private HoldTracker _holds;
        private readonly Queue<KeyValuePair<ReadyActivation, string[]>> _raised = new Queue<KeyValuePair<ReadyActivation, string[]>>();
        private volatile bool _rearmSave;

        /// <summary>Reasons whose retry re-runs the spawn (the refused copy was closed).</summary>
        public static readonly string[] SpawnHoldReasons =
        {
            "builder-structure", "structure-hash", "spawn-timeout", "member-missing", "deserialize-blueprint", "block-count",
            // L1-19: the operator saw the grid is not in this world; respawn under a fresh claim.
            ReasonClaimUnsaved
        };

        /// <summary>L1-19: a claim from an earlier boot, no receipt, and the loaded world may hold the spawn.</summary>
        public const string ReasonClaimUnsaved = "dest-claim-unsaved";

        /// <summary>L1-19: how often, and how many times, a refused offer read is tried again.</summary>
        public const int OfferForbiddenRetrySeconds = 10;
        public const int OfferForbiddenRetries = 90;

        /// <summary>Reasons whose retry or release waits for the next durable save.</summary>
        public static readonly string[] SaveHoldReasons = { "dest-save-contradicted", "dest-save-uncertain" };
        private Dictionary<string, object> _offerData;
        private byte[] _offerPayload;
        private bool _offerFinished;
        private int _offerStatus = -1;

        /// <summary>L1-19: the session the Controller's offer says this credential acts for (re-granted), or empty.</summary>
        private string _offerSuccessor = string.Empty;
        private int _offerForbidden;
        private DateTime _offerRetryUtc = DateTime.MinValue;

        public DestinationWorker(DestinationOptions options, ActivationClaimStore claims)
        {
            _options = options;
            _claims = claims;
            _holds = new HoldTracker(options.Client, "destination", (name, pairs) => Report("dest-" + name, pairs));
            LoadReceipt();
        }

        /// <summary>
        /// L1-19: a claim left by a crashed boot missed the world this boot
        /// loaded only if both times are known and every world file was written
        /// before the claim. Anything unknown counts as "may be in the world".
        /// </summary>
        public static bool ClaimMissedTheWorld(DateTime? claimedUtc, DateTime? worldWrittenUtc)
        {
            return claimedUtc.HasValue && worldWrittenUtc.HasValue && worldWrittenUtc.Value < claimedUtc.Value;
        }

        /// <summary>
        /// L1-19: the newest write time of the world files a load reads
        /// (Sandbox.sbc, Sandbox_config.sbc, SANDBOX_0_0_0_.sbs and its binary
        /// form), or null when the folder or its files cannot be read.
        /// </summary>
        public static DateTime? WorldWrittenUtc(string directory)
        {
            if (string.IsNullOrEmpty(directory))
            {
                return null;
            }

            try
            {
                if (!Directory.Exists(directory))
                {
                    return null;
                }

                DateTime? newest = null;
                foreach (var file in Directory.GetFiles(directory))
                {
                    if (!Path.GetFileName(file).StartsWith("sandbox", StringComparison.OrdinalIgnoreCase))
                    {
                        continue;
                    }

                    var written = File.GetLastWriteTimeUtc(file);
                    if (!newest.HasValue || written > newest.Value)
                    {
                        newest = written;
                    }
                }

                return newest;
            }
            catch (Exception)
            {
                return null;
            }
        }

        /// <summary>L1-19: a claim written since this process started is this boot's own.</summary>
        public static bool ClaimedThisBoot(DateTime? claimedUtc, DateTime? bootUtc)
        {
            return claimedUtc.HasValue && bootUtc.HasValue && claimedUtc.Value >= bootUtc.Value;
        }

        private static DateTime? BootUtc()
        {
            try
            {
                return System.Diagnostics.Process.GetCurrentProcess().StartTime.ToUniversalTime();
            }
            catch (Exception)
            {
                return null;
            }
        }

        /// <summary>L1-19: after this many refused offer reads (about 15 minutes), stop as before.</summary>
        public static bool OfferForbiddenFinal(int tries)
        {
            return tries >= OfferForbiddenRetries;
        }

        private static string Stamp(DateTime? value)
        {
            return value.HasValue ? value.Value.ToString("o", CultureInfo.InvariantCulture) : "unknown";
        }

        /// <summary>Any thread: the tick refused <paramref name="ready"/> and holds it for operator review.</summary>
        public void RaiseHold(ReadyActivation ready, string reason, string detail)
        {
            lock (_gate)
            {
                _raised.Enqueue(new KeyValuePair<ReadyActivation, string[]>(ready, new[] { reason, detail ?? string.Empty }));
            }
        }

        /// <summary>Game thread: true once after an operator released or retried a save hold.</summary>
        public bool TakeRearmSave()
        {
            if (!_rearmSave)
            {
                return false;
            }

            _rearmSave = false;
            return true;
        }

        public bool Bridged
        {
            get { return _options.Client != null; }
        }

        /// <summary>True while a save receipt waits for a definitive acknowledge answer.</summary>
        public bool AcknowledgePending
        {
            get { return _pendingAcknowledge != null && !_acknowledgeFinished; }
        }

        /// <summary>
        /// L1-14a: the acknowledge of this arrival's save landed (durable marker).
        /// L1-21a: only an accepted one; a refusal is never "acknowledged".
        /// </summary>
        public bool Acknowledged
        {
            get { return _acknowledgeFinished && _acknowledgeAccepted; }
        }

        /// <summary>L1-21a: the save acknowledgement was refused and waits on the owner's hold review.</summary>
        public bool AcknowledgeRefused
        {
            get { return _ackRefused; }
        }

        /// <summary>
        /// L1-14a, any thread: nothing in flight. The offer is finished (taken,
        /// refused or already saved), nothing waits for the tick, no save waits
        /// for its receipt, no acknowledge is pending and no hold is open. A
        /// settled arrival gives up its worker slot; it never starts again in
        /// this boot.
        /// </summary>
        public bool Settled
        {
            get
            {
                lock (_gate)
                {
                    if (_ready.Count > 0 || _saved.Count > 0 || _raised.Count > 0)
                    {
                        return false;
                    }
                }

                return (_offerFinished || !Bridged) && _awaitingDurable.Count == 0 && !AcknowledgePending && !_holds.HasOpen;
            }
        }

        public void Start()
        {
            if (_thread != null)
            {
                return;
            }

            _thread = new Thread(Loop) { IsBackground = true, Name = "heimdall-destination-io" };
            _thread.Start();
        }

        public void Dispose()
        {
            _stop.Set();
            if (_thread != null && !_thread.Join(5000))
            {
                Report("dest-worker-stop-timeout");
            }

            Flush();
        }

        /// <summary>Game thread: take at most one item, never blocking.</summary>
        public bool TryTakeReady(out ReadyActivation ready)
        {
            lock (_gate)
            {
                if (_ready.Count == 0)
                {
                    ready = null;
                    return false;
                }

                ready = _ready.Dequeue();
                return true;
            }
        }

        /// <summary>
        /// Any thread: a save that began after <paramref name="ready"/> was spawned
        /// as <paramref name="entityId"/> has completed. The worker writes the
        /// durable receipt and acknowledges it.
        /// </summary>
        public void ReportSaved(ReadyActivation ready, long entityId, string worldDirectory, DateTime saveBeganUtc)
        {
            ReportSaved(ready, entityId, new[] { entityId }, worldDirectory, saveBeganUtc);
        }

        /// <summary>A group: <paramref name="entityId"/> is the root, <paramref name="entityIds"/> every member.</summary>
        public void ReportSaved(ReadyActivation ready, long entityId, long[] entityIds, string worldDirectory, DateTime saveBeganUtc)
        {
            lock (_gate)
            {
                _saved.Enqueue(new PendingSave
                {
                    Ready = ready,
                    EntityId = entityId,
                    EntityIds = entityIds ?? new[] { entityId },
                    WorldDirectory = worldDirectory,
                    BeganUtc = saveBeganUtc,
                    ReportedUtc = DateTime.UtcNow
                });
            }
        }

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
                if (!_requestWritten)
                {
                    _requestWritten = true;
                    if (_options.RequestGrid > 0)
                    {
                        WriteRequest();
                    }
                }

                ProcessInbox();
                ProcessOffer();
                ProcessSaves();
                ProcessAcknowledge();
                ProcessHolds();
            }
            catch (Exception error)
            {
                Report("dest-error", "reason", error.GetType().Name + ": " + error.Message);
            }
            finally
            {
                Flush();
            }
        }

        private void WriteRequest()
        {
            if (string.IsNullOrEmpty(_options.Channel))
            {
                Report("dest-error", "reason", "no channel directory was given");
                return;
            }

            var outbox = Path.Combine(_options.Channel, "outbox");
            Directory.CreateDirectory(outbox);
            var requestId = "req-" + DateTime.UtcNow.ToString("yyyyMMddHHmmssfff", CultureInfo.InvariantCulture);
            var request = new Dictionary<string, object>
            {
                { "schema", "heimdall.transfer.request.v1" },
                { "requestId", requestId },
                { "grid", _options.RequestGrid.ToString(CultureInfo.InvariantCulture) },
                { "maxBlocks", 200000 }
            };
            var target = Path.Combine(outbox, "request.json");
            StagingFiles.PublishReplace(target, new JavaScriptSerializer().Serialize(request));
            Report("dest-requested", "requestId", requestId, "grid", Number(_options.RequestGrid), "path", target);
        }

        private int ReadyCount
        {
            get
            {
                lock (_gate)
                {
                    return _ready.Count;
                }
            }
        }

        private void ProcessInbox()
        {
            if (string.IsNullOrEmpty(_options.Channel) || ReadyCount >= _options.MaxReady)
            {
                return;
            }

            var inbox = Path.Combine(_options.Channel, "inbox");
            if (!Directory.Exists(inbox))
            {
                return;
            }

            var files = Directory.GetFiles(inbox, "*.json");
            Array.Sort(files, StringComparer.OrdinalIgnoreCase);
            foreach (var file in files)
            {
                var name = Path.GetFileName(file);
                if (_done.Contains(name))
                {
                    continue;
                }

                bool finished;
                try
                {
                    finished = ProcessEnvelope(name, file, inbox);
                }
                catch (Exception error)
                {
                    finished = true;
                    Report("dest-error", "envelope", name, "reason", error.GetType().Name + ": " + error.Message);
                }

                if (finished)
                {
                    _done.Add(name);
                }

                if (ReadyCount >= _options.MaxReady)
                {
                    return;
                }
            }
        }

        /// <summary>Returns false to retry the envelope on a later loop (the Controller was not ready).</summary>
        private bool ProcessEnvelope(string name, string path, string inbox)
        {
            string reason;
            var envelopeBytes = StagingFiles.ReadCapped(path, StagingFiles.MaxEnvelopeBytes, out reason);
            if (envelopeBytes == null)
            {
                return Refuse(name, "envelope-" + reason);
            }

            var data = new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(
                new UTF8Encoding(false, true).GetString(envelopeBytes));
            if (data == null)
            {
                return Refuse(name, "envelope-unreadable");
            }

            return ProcessData(name, data, inbox, null);
        }

        /// <summary>
        /// One envelope, from the inbox (<paramref name="inbox"/> set, payload by
        /// name) or from the Controller's offer (<paramref name="offered"/> set).
        /// Every check is the same either way.
        /// </summary>
        private bool ProcessData(string name, Dictionary<string, object> data, string inbox, byte[] offered)
        {
            string reason;
            var schema = Field(data, "schema");
            if (schema == "heimdall.transfer.request.v1")
            {
                return Refuse(name, "not-an-envelope");
            }

            var v2 = schema == EnvelopeV2;
            if (schema != "heimdall.transfer.v1" && !v2)
            {
                return Refuse(name, "schema", "actual", schema);
            }

            // A v2 envelope carries the committed proposal; only channel mode
            // can act on it (it stages over the channel).
            WireProposal envelopeProposal = null;
            if (v2)
            {
                if (!Bridged)
                {
                    return Refuse(name, "v2-needs-channel");
                }

                envelopeProposal = TransferWire.ProposalFromWire(data.ContainsKey("proposal") ? data["proposal"] as Dictionary<string, object> : null);
                if (envelopeProposal == null)
                {
                    return Refuse(name, "envelope-proposal");
                }

                if (envelopeProposal.AttemptKey != _options.AttemptKey || envelopeProposal.LogicalGrid != _options.LogicalGrid)
                {
                    return Refuse(name, "envelope-attempt", "attemptKey", envelopeProposal.AttemptKey);
                }

                // Restarted after the save: never authorize this attempt again.
                var receiptPath = ChannelFile(ReceiptFile);
                if (_pendingAcknowledge != null || (receiptPath != null && File.Exists(receiptPath)))
                {
                    return Refuse(name, ReasonAlreadySaved, "reasonCategory", "activation-grant");
                }

                // L1-19: the Controller's own offer may name this credential
                // as the re-granted successor; an inbox file never can.
                var own = _options.Client.Credential;
                var actsFor = SameHex(envelopeProposal.DestinationSession, own.Session) ||
                              (offered != null && SameHex(_offerSuccessor, own.Session));
                if (envelopeProposal.DestinationNode != own.Node || !SameHex(envelopeProposal.DestinationWorld, own.World) ||
                    !actsFor || !SameHex(envelopeProposal.Cluster, own.Cluster))
                {
                    return Refuse(name, ReasonGrantSession, "reasonCategory", "activation-grant");
                }
            }

            // These exact bytes are hashed here and deserialized on the tick.
            var payload = offered;
            if (payload == null)
            {
                var payloadName = Field(data, "payload");
                var payloadPath = StagingFiles.ResolveInside(inbox, payloadName, out reason);
                if (payloadPath == null)
                {
                    return Refuse(name, reason, "payload", payloadName);
                }

                payload = StagingFiles.ReadCapped(payloadPath, StagingFiles.MaxPayloadBytes, out reason);
                if (payload == null)
                {
                    return Refuse(name, reason, "payload", payloadName);
                }
            }

            var digest = Sha256Hex(payload);
            var declaredDigest = Field(data, "payloadSha256");
            if (!string.Equals(digest, declaredDigest, StringComparison.OrdinalIgnoreCase))
            {
                return Refuse(name, "payload-sha256", "expected", declaredDigest, "actual", digest);
            }

            // An offer carries no block count (the structure digest covers it);
            // a file envelope must declare one.
            int declaredBlocks = 0;
            if (offered == null &&
                (!int.TryParse(Field(data, "blocks"), NumberStyles.None, CultureInfo.InvariantCulture, out declaredBlocks) ||
                 declaredBlocks <= 0))
            {
                return Refuse(name, "block-count-missing");
            }

            var declaredHash = Field(data, v2 ? "structureSha256" : "structureHash");
            if (!TransferWire.IsHex(declaredHash, 64))
            {
                return Refuse(name, "structure-missing");
            }

            var ready = new ReadyActivation
            {
                Envelope = name,
                EnvelopeRequestId = Field(data, "requestId"),
                Payload = payload,
                PayloadSha256 = digest,
                StructuralSha256 = declaredHash.ToLowerInvariant(),
                DeclaredBlocks = declaredBlocks,
                StructureScheme = v2 ? Field(data, "structureScheme") : string.Empty
            };

            // F2 gate, before any Controller command or claim (nothing has spawned): a character
            // payload spawns only for an authority row whose kind is player,
            // which the Controller allows only with --player-transfer; a player
            // row never spawns a grid.
            byte[] inner;
            Dictionary<long, string> carried;
            string subject;
            List<Dictionary<string, object>> passengers;
            if (!TransferPayload.TryUnwrap(payload, out inner, out carried, out subject, out passengers))
            {
                subject = TransferPayload.SubjectGrid;
                passengers = new List<Dictionary<string, object>>();
            }

            if (subject != TransferPayload.SubjectGrid && subject != TransferPayload.SubjectCharacter)
            {
                return Refuse(name, "payload-subject", "actual", subject);
            }

            ready.Subject = subject;
            if (Bridged)
            {
                var row = _options.Client.Get("/v1/authority/" + _options.LogicalGrid);
                if (row.Outcome != BridgeOutcome.Accepted)
                {
                    return Pending(name, "kind-unavailable", row);
                }

                var kind = string.IsNullOrEmpty(row.Field("kind")) ? "grid" : row.Field("kind");
                if ((subject == TransferPayload.SubjectCharacter) != (kind == "player"))
                {
                    return Refuse(name, "subject-kind", "subject", subject, "kind", kind);
                }

                // F3: only a ship-with-players row may carry seated players.
                if (passengers.Count > 0 && kind != "ship-with-players")
                {
                    return Refuse(name, "occupied", "passengers", Number(passengers.Count), "kind", kind);
                }
            }
            else if (subject == TransferPayload.SubjectCharacter || passengers.Count > 0)
            {
                return Refuse(name, "subject-kind", "subject", subject, "kind", "no-controller");
            }

            if (v2)
            {
                var staged = StageByChannel(name, ready, envelopeProposal);
                if (staged != null)
                {
                    return staged.Value;
                }
            }

            var authorized = Bridged ? AuthorizeByChannel(name, ready) : AuthorizeByFile(name, ready);
            if (authorized != null)
            {
                return authorized.Value;
            }

            // Claim the one dispatch for this attempt durably before the tick can
            // see the payload. A crash after this point holds; it never respawns.
            if (!_claims.TryClaim(digest))
            {
                var claimReason = _claims.LastReason;
                var claimedUtc = _claims.ClaimedUtc();
                if (claimReason != ActivationClaimStore.ReasonAlreadyDispatched || !Bridged ||
                    ClaimedThisBoot(claimedUtc, BootUtc()))
                {
                    // This boot's own claim: the one dispatch already happened.
                    return Refuse(name, claimReason, "reasonCategory", "activation-grant");
                }

                // L1-19: an earlier boot claimed this attempt and crashed before
                // its receipt. If every world file this boot loaded was written
                // before that claim, the spawn cannot be in this world: claim
                // again and spawn once. Otherwise the owner decides.
                var worldUtc = WorldWrittenUtc(_options.WorldDirectory);
                if (!ClaimMissedTheWorld(claimedUtc, worldUtc))
                {
                    var detail = "claimed " + Stamp(claimedUtc) + ", world written " + Stamp(worldUtc) +
                                 ": check this server's world for the grid before you retry (retry spawns it once more).";
                    _holds.Raise(ready.Proposal, ReasonClaimUnsaved, detail, ready);
                    return Refuse(name, ReasonClaimUnsaved, "claimedUtc", Stamp(claimedUtc), "worldUtc", Stamp(worldUtc), "held", "true");
                }

                _claims.Release("world-predates-claim");
                Report("dest-claim-released", "envelope", name, "reason", "world-predates-claim", "claimedUtc", Stamp(claimedUtc), "worldUtc", Stamp(worldUtc));
                if (!_claims.TryClaim(digest))
                {
                    return Refuse(name, _claims.LastReason, "reasonCategory", "activation-grant");
                }
            }

            lock (_gate)
            {
                _ready.Enqueue(ready);
            }

            Report("dest-authorized", "envelope", name, "payloadSha256", digest, "mode", Bridged ? "channel" : "grant-file");
            return true;
        }

        private ActivationScope Scope(ReadyActivation ready)
        {
            return new ActivationScope
            {
                Schema = ActivationScope.SchemaName,
                AttemptKey = _options.AttemptKey ?? string.Empty,
                LogicalGridId = _options.LogicalGrid ?? string.Empty,
                DestinationNode = _options.Node ?? string.Empty,
                PayloadSha256 = ready.PayloadSha256,
                StructuralSha256 = ready.StructuralSha256
            };
        }

        /// <returns>null when authorized; otherwise whether the envelope is finished.</returns>
        private bool? AuthorizeByFile(string name, ReadyActivation ready)
        {
            ActivationGrant grant = null;
            if (!string.IsNullOrEmpty(_options.LegacyGrantPath))
            {
                string reason;
                var bytes = StagingFiles.ReadCapped(_options.LegacyGrantPath, StagingFiles.MaxEnvelopeBytes, out reason);
                if (bytes != null)
                {
                    try
                    {
                        grant = ActivationGrant.FromJson(new UTF8Encoding(false, true).GetString(bytes));
                    }
                    catch (Exception)
                    {
                        return Refuse(name, ActivationGrantValidator.ReasonGrantMalformed, "reasonCategory", "activation-grant");
                    }
                }
            }

            var validation = ActivationGrantValidator.Validate(grant, Scope(ready));
            if (!validation.Allowed)
            {
                return Refuse(name, validation.Reason, "reasonCategory", "activation-grant");
            }

            return null;
        }

        /// <returns>null when authorized; otherwise whether the envelope is finished.</returns>
        private bool? AuthorizeByChannel(string name, ReadyActivation ready)
        {
            var client = _options.Client;
            var credential = client.Credential;
            ready.Arrival = _autoArrival;
            var grantPath = "/v1/authority/" + _options.LogicalGrid + "/activation";
            ActivationGrant grant;
            WireProposal proposal;
            for (var round = 0; ; round++)
            {
                var read = client.Get(grantPath);
                if (read.Outcome == BridgeOutcome.Refused && (read.Status == 401 || read.Status == 403))
                {
                    // This credential can never read the grant (superseded or not
                    // the committed destination): definitive, never retried.
                    return Refuse(name, ReasonGrantForbidden, "status", Number(read.Status), "reasonCategory", "activation-grant");
                }

                if (read.Outcome != BridgeOutcome.Accepted || read.Json == null)
                {
                    return Pending(name, ReasonGrantUnavailable, read);
                }

                grant = ActivationGrant.FromDictionary(read.Json);
                string reason;
                proposal = TransferWire.ProposalFromGrant(grant, out reason);
                if (proposal == null)
                {
                    return Refuse(name, reason, "reasonCategory", "activation-grant");
                }

                // The session check closes F16's missing hook: the host-enrolled
                // session in the bridge file must be the committed destination.
                // L1-19: or a later session of this node that the Controller
                // re-granted after the committed one was revoked unsaved.
                if (proposal.DestinationNode != credential.Node ||
                    !SameHex(proposal.DestinationWorld, credential.World) ||
                    !(SameHex(proposal.DestinationSession, credential.Session) || SameHex(grant.SuccessorSession, credential.Session)) ||
                    !SameHex(proposal.Cluster, credential.Cluster))
                {
                    return Refuse(name, ReasonGrantSession, "reasonCategory", "activation-grant");
                }

                if (grant.State == ActivationGrant.StateGranted || round > 0)
                {
                    break;
                }

                if (grant.Phase == "DestinationStaged" && _options.AutoGrant)
                {
                    // F3: ask the Controller to grant by policy. It answers only
                    // for a boundary or gate attempt whose terms all hold; an
                    // operator move stays waiting for the operator. Either way
                    // the next loop re-reads the grant.
                    return AskAutoGrant(name);
                }

                if (grant.Phase != "DestinationGranted")
                {
                    return Pending(name, ReasonGrantNotReady + ":" + grant.Phase, read);
                }

                // The one activation for this attempt and this destination session.
                long revision;
                if (!long.TryParse(grant.Revision, NumberStyles.None, CultureInfo.InvariantCulture, out revision))
                {
                    return Refuse(name, TransferWire.ReasonGrantIdentity, "reasonCategory", "activation-grant");
                }

                var requestId = TransferWire.RequestId("activate", proposal.AttemptKey, credential.Session);
                var activate = client.Post(
                    "/v1/authority/" + _options.LogicalGrid + "/commands",
                    TransferWire.Request(requestId, revision, "activate", TransferWire.ProposalOnly(proposal)));
                if (activate.Outcome == BridgeOutcome.Uncertain)
                {
                    return Pending(name, ReasonActivateUncertain, activate);
                }

                if (activate.Outcome == BridgeOutcome.Refused)
                {
                    _holds.Raise(proposal, "activate-refused", activate.Field("error"), ready);
                    return Refuse(name, ReasonActivateRefused, "error", activate.Field("error"), "status", Number(activate.Status));
                }

                Report(
                    "dest-activated",
                    "envelope", name,
                    "requestId", requestId,
                    "revision", activate.Field("revision"),
                    "newActivation", activate.Field("newActivation"),
                    "replayedRequest", activate.Field("replayedRequest"));
            }

            var validation = ActivationGrantValidator.Validate(grant, Scope(ready));
            if (!validation.Allowed)
            {
                return Refuse(name, validation.Reason, "reasonCategory", "activation-grant", "grantReason", validation.GrantReason ?? string.Empty);
            }

            ready.Proposal = proposal;
            ready.GrantRevision = grant.Revision;
            return null;
        }

        /// <summary>
        /// Slice D: no relay. The Controller holds the bytes the fenced source
        /// offered; only this destination session can read them. They go through
        /// exactly the same checks as an inbox envelope.
        /// </summary>
        private double[] _autoArrival;

        public const string AutoAttempt = "auto";
        public const string AutoAttemptFile = "auto-attempt.txt";

        /// <summary>
        /// F3 (HEIMDALL_DEST_ATTEMPT=auto): a boundary or gate crossing creates
        /// its attempt key on the source, so the destination cannot be told it
        /// in advance. It takes the attempt the Controller committed in the
        /// offer for its logical grid (a proposal naming this very session is
        /// checked later as always) and pins it durably: a channel serves one
        /// attempt, and a restart keeps the pin, so a later, different attempt
        /// is still refused (envelope-attempt).
        /// </summary>
        private void PinAutoAttempt(Dictionary<string, object> offered)
        {
            if (_options.AttemptKey != AutoAttempt)
            {
                return;
            }

            var path = ChannelFile(AutoAttemptFile);
            string reason;
            var pinned = path == null ? null : StagingFiles.ReadCapped(path, 1024, out reason);
            if (pinned != null)
            {
                _options.AttemptKey = new UTF8Encoding(false).GetString(pinned).Trim();
                Report("dest-auto-attempt", "attemptKey", _options.AttemptKey, "source", "pinned");
                return;
            }

            var proposal = TransferWire.ProposalFromWire(offered);
            if (proposal == null || path == null)
            {
                return;
            }

            StagingFiles.PublishExclusive(path, proposal.AttemptKey);
            _options.AttemptKey = proposal.AttemptKey;
            Report("dest-auto-attempt", "attemptKey", _options.AttemptKey, "source", "offer");
        }

        private void ProcessOffer()
        {
            if (!Bridged || string.IsNullOrEmpty(_options.LogicalGrid) || _offerFinished || ReadyCount >= _options.MaxReady)
            {
                return;
            }

            var name = "offer-" + _options.LogicalGrid;

            // Restarted after the save: never authorize this attempt again, and
            // do not even fetch the bytes.
            var receiptPath = ChannelFile(ReceiptFile);
            if (_pendingAcknowledge != null || (receiptPath != null && File.Exists(receiptPath)))
            {
                _offerFinished = true;
                Refuse(name, ReasonAlreadySaved, "reasonCategory", "activation-grant");
                return;
            }

            if (_offerData == null)
            {
                if (DateTime.UtcNow < _offerRetryUtc)
                {
                    return;
                }

                var read = _options.Client.Get("/v1/authority/" + _options.LogicalGrid + "/offer");
                if (read.Outcome != BridgeOutcome.Accepted || read.Json == null)
                {
                    if (read.Status != 404 && _offerStatus != read.Status)
                    {
                        _offerStatus = read.Status;
                        Report("dest-offer-unavailable", "status", Number(read.Status), "error", read.Field("error"));
                    }

                    if (read.Status == 401 || read.Status == 403)
                    {
                        // L1-19: a restarted destination is refused until the
                        // Controller re-grants the attempt to its new session
                        // (at re-enrollment, or the owner's retry of the hold).
                        // Try again for a while; then give up as before.
                        if (!OfferForbiddenFinal(++_offerForbidden))
                        {
                            _offerRetryUtc = DateTime.UtcNow.AddSeconds(OfferForbiddenRetrySeconds);
                            return;
                        }

                        Report("dest-offer-forbidden-final", "tries", Number(_offerForbidden));
                        _offerFinished = true;
                    }

                    return;
                }

                _offerSuccessor = read.Field("successorSession") ?? string.Empty;

                var hex = read.Field("payloadHex");
                var bytes = TransferWire.FromHex(hex, StagingFiles.MaxPayloadBytes);
                if (read.Field("schema") != TransferWire.OfferSchema || bytes == null)
                {
                    _offerFinished = true;
                    Report("dest-refused", "envelope", name, "reason", "offer-malformed");
                    return;
                }

                _offerPayload = bytes;
                _offerData = new Dictionary<string, object>
                {
                    { "schema", EnvelopeV2 },
                    { "requestId", "offer" },
                    { "payloadSha256", read.Field("payloadSha256") },
                    { "structureSha256", read.Field("structuralSha256") },
                    { "structureScheme", TransferWire.ChannelStructureScheme },
                    { "proposal", read.Json.ContainsKey("proposal") ? read.Json["proposal"] : null }
                };
                Report("dest-offer-received", "bytes", Number(bytes.LongLength), "phase", read.Field("phase"), "revision", read.Field("revision"));
                PinAutoAttempt(_offerData["proposal"] as Dictionary<string, object>);
            }

            bool finished;
            try
            {
                finished = ProcessData(name, _offerData, null, _offerPayload);
            }
            catch (Exception error)
            {
                finished = true;
                Report("dest-error", "envelope", name, "reason", error.GetType().Name + ": " + error.Message);
            }

            if (finished)
            {
                _offerFinished = true;
                _offerData = null;
                _offerPayload = null;
            }
        }

        /// <summary>
        /// The destination stages the exact bytes it holds, once the source is
        /// fenced. Returns null to continue to the grant, otherwise whether the
        /// envelope is finished.
        /// </summary>
        private bool? StageByChannel(string name, ReadyActivation ready, WireProposal proposal)
        {
            var client = _options.Client;
            var read = client.Get("/v1/authority/" + proposal.LogicalGrid);
            if (read.Outcome == BridgeOutcome.Refused && (read.Status == 401 || read.Status == 403))
            {
                return Refuse(name, ReasonGrantForbidden, "status", Number(read.Status), "reasonCategory", "activation-grant");
            }

            long revision;
            if (read.Outcome != BridgeOutcome.Accepted || read.Json == null ||
                !long.TryParse(read.Field("revision"), NumberStyles.None, CultureInfo.InvariantCulture, out revision))
            {
                return Pending(name, ReasonGrantUnavailable, read);
            }

            var phase = read.Field("phase");
            if (phase == "DestinationStaged")
            {
                return _options.AutoGrant ? AskAutoGrant(name) : Pending(name, ReasonGrantNotReady + ":" + phase, read);
            }

            if (phase != "SourceFenced")
            {
                // Granted or later: the grant path decides.
                return null;
            }

            var credential = client.Credential;
            var requestId = TransferWire.RequestId("stage", proposal.AttemptKey, credential.Session, ready.PayloadSha256);
            var stage = client.Post(
                "/v1/authority/" + proposal.LogicalGrid + "/commands",
                TransferWire.Request(
                    requestId,
                    revision,
                    "stage",
                    TransferWire.Stage(proposal, ready.PayloadSha256, ready.StructuralSha256, TransferWire.Hex(ready.Payload))));
            if (stage.Outcome == BridgeOutcome.Uncertain)
            {
                return Pending(name, ReasonStageUncertain, stage);
            }

            if (stage.Outcome == BridgeOutcome.Refused)
            {
                _holds.Raise(proposal, "stage-refused", stage.Field("error"), ready);
                return Refuse(name, ReasonStageRefused, "error", stage.Field("error"), "status", Number(stage.Status));
            }

            Report(
                "dest-staged",
                "envelope", name,
                "requestId", requestId,
                "revision", stage.Field("revision"),
                "replayedRequest", stage.Field("replayedRequest"),
                "bytes", Number(ready.Payload.LongLength));
            return _options.AutoGrant ? AskAutoGrant(name) : Pending(name, ReasonGrantNotReady + ":DestinationStaged", stage);
        }

        private void ProcessHolds()
        {
            while (true)
            {
                KeyValuePair<ReadyActivation, string[]> raised;
                lock (_gate)
                {
                    if (_raised.Count == 0)
                    {
                        break;
                    }

                    raised = _raised.Dequeue();
                }

                var proposal = raised.Key == null ? null : raised.Key.Proposal;
                _holds.Raise(proposal, raised.Value[0], raised.Value[1], raised.Key);
            }

            foreach (var resolved in _holds.Poll())
            {
                var spawn = Array.IndexOf(SpawnHoldReasons, resolved.Reason) >= 0;
                var save = Array.IndexOf(SaveHoldReasons, resolved.Reason) >= 0;
                if (resolved.Reason == ReasonAckRefused)
                {
                    if (resolved.Action == "retry" || resolved.Action == "release")
                    {
                        // The owner fixed the cause: resend the same request.
                        _ackRefused = false;
                        _ackHoldRaised = false;
                        var refusedMarker = ChannelFile(AckRefusedFile);
                        if (refusedMarker != null && File.Exists(refusedMarker))
                        {
                            File.Delete(refusedMarker);
                        }

                        Report("dest-hold-resend-ack", "id", resolved.Id.ToString(CultureInfo.InvariantCulture), "action", resolved.Action);
                    }
                    else
                    {
                        FinishRefusedAcknowledge("operator-" + resolved.Action);
                    }
                }
                else if (resolved.Action == "retry" && spawn)
                {
                    // The refused copy was closed; the operator authorized one
                    // more spawn under a fresh claim.
                    var released = _claims.Release(resolved.Note);
                    _offerFinished = false;
                    _offerData = null;
                    _offerPayload = null;
                    _done.Clear();
                    Report("dest-hold-retry", "id", resolved.Id.ToString(CultureInfo.InvariantCulture), "reason", resolved.Reason, "claimReleased", released ? "true" : "false");
                }
                else if (save && (resolved.Action == "retry" || resolved.Action == "release"))
                {
                    _rearmSave = true;
                    Report("dest-hold-rearm-save", "id", resolved.Id.ToString(CultureInfo.InvariantCulture), "reason", resolved.Reason, "action", resolved.Action);
                }
                else if (resolved.Action == "retry")
                {
                    _offerFinished = false;
                    _offerData = null;
                    _offerPayload = null;
                    _done.Clear();
                    Report("dest-hold-retry", "id", resolved.Id.ToString(CultureInfo.InvariantCulture), "reason", resolved.Reason, "claimReleased", "false");
                }
                else
                {
                    Report("dest-hold-closed", "id", resolved.Id.ToString(CultureInfo.InvariantCulture), "reason", resolved.Reason, "action", resolved.Action);
                    if (resolved.Action == "abandon")
                    {
                        var ready = resolved.Context as ReadyActivation;
                        InboundTerminal(SdkEvents.Aborted, "operator-abandon:" + resolved.Reason, ready == null ? null : ready.Proposal);
                    }
                }
            }
        }

        /// <summary>
        /// A completed save becomes a receipt only once it is durable: the engine
        /// reports no save in progress and the world file written after the save
        /// began contains the spawned entity.
        /// </summary>
        private void ProcessSaves()
        {
            lock (_gate)
            {
                while (_saved.Count > 0)
                {
                    _awaitingDurable.Add(_saved.Dequeue());
                }
            }

            foreach (var pending in new List<PendingSave>(_awaitingDurable))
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
                    state = SaveEvidence.Check(pending.WorldDirectory, pending.EntityIds, true, pending.BeganUtc, _options.EngineSaving(), out detail);
                }

                var waited = (DateTime.UtcNow - pending.ReportedUtc).TotalMilliseconds;
                if (state == SaveDurability.Durable)
                {
                    _awaitingDurable.Remove(pending);
                    Report("dest-save-durable", "id", Number(pending.EntityId), "waitedMs", ((long)waited).ToString(CultureInfo.InvariantCulture), "detail", detail);
                    WriteReceipt(pending.Ready, pending.EntityId, pending.EntityIds);
                }
                else if (state == SaveDurability.Contradicted)
                {
                    // The save on disk does not hold the copy: never acknowledge it.
                    _awaitingDurable.Remove(pending);
                    Report("dest-save-contradicted", "id", Number(pending.EntityId), "detail", detail, "held", "true");
                    _holds.Raise(pending.Ready.Proposal, "dest-save-contradicted", detail, pending.Ready);
                }
                else if (waited > _options.DurableTimeoutSeconds * 1000.0)
                {
                    _awaitingDurable.Remove(pending);
                    Report("dest-save-uncertain", "id", Number(pending.EntityId), "detail", detail, "held", "true");
                    _holds.Raise(pending.Ready.Proposal, "dest-save-uncertain", detail, pending.Ready);
                }
                else if (pending.LastDetail != detail)
                {
                    pending.LastDetail = detail;
                    Report("dest-save-waiting", "id", Number(pending.EntityId), "detail", detail);
                }
            }
        }

        private string ChannelFile(string name)
        {
            return string.IsNullOrEmpty(_options.Channel) ? null : Path.Combine(_options.Channel, name);
        }

        /// <summary>
        /// Durable first: the receipt (with the exact acknowledge request) is on
        /// disk before anything is sent, so a lost reply or a restart resends the
        /// same bytes. Only the first save after the spawn makes a receipt.
        /// </summary>
        private void WriteReceipt(ReadyActivation ready, long entityId, long[] members)
        {
            var path = ChannelFile(ReceiptFile);
            if (path == null)
            {
                return;
            }

            if (File.Exists(path))
            {
                Report("dest-save-ignored", "reason", "receipt-exists", "id", Number(entityId));
                return;
            }

            var generation = NextSaveGeneration();
            var localEntity = entityId.ToString(CultureInfo.InvariantCulture);
            var receipt = new Dictionary<string, object>
            {
                { "schema", ReceiptSchema },
                { "attemptKey", _options.AttemptKey ?? string.Empty },
                { "logicalGrid", _options.LogicalGrid ?? string.Empty },
                { "localEntity", localEntity },
                { "members", Array.ConvertAll(members ?? new[] { entityId }, id => id.ToString(CultureInfo.InvariantCulture)) },
                { "owners", OwnerMap(ready.Owners) },
                { "saveGeneration", generation },
                { "payloadSha256", ready.PayloadSha256 },
                { "structuralSha256", ready.StructuralSha256 },
                { "recordedUtc", DateTime.UtcNow.ToString("o", CultureInfo.InvariantCulture) },
                { "gridNames", ready.GridNames ?? new string[0] },
                { "peerNode", ready.Proposal == null ? string.Empty : ready.Proposal.SourceNode ?? string.Empty }
            };
            if (Bridged && ready.Proposal != null)
            {
                var credential = _options.Client.Credential;
                long revision;
                long.TryParse(ready.GrantRevision, NumberStyles.None, CultureInfo.InvariantCulture, out revision);
                var requestId = TransferWire.RequestId(
                    "acknowledge",
                    ready.Proposal.AttemptKey,
                    credential.Session,
                    localEntity,
                    generation,
                    ready.PayloadSha256);
                receipt["acknowledge"] = TransferWire.Request(
                    requestId,
                    revision,
                    "acknowledge",
                    TransferWire.Acknowledge(
                        ready.Proposal,
                        // The replica names the proposal's destination session:
                        // the same as this credential's, except for a re-granted
                        // later session (L1-19), which saves for it and is
                        // accepted as its successor.
                        TransferWire.Replica(credential.Node, credential.World, ready.Proposal.DestinationSession, localEntity),
                        generation,
                        ready.PayloadSha256,
                        ready.StructuralSha256));
            }

            if (!StagingFiles.PublishExclusive(path, new JavaScriptSerializer().Serialize(receipt)))
            {
                Report("dest-save-ignored", "reason", "receipt-exists", "id", Number(entityId));
                return;
            }

            Report("dest-save-receipt", "id", localEntity, "saveGeneration", generation, "path", path);
            LoadReceipt();
        }

        private static Dictionary<string, object> OwnerMap(Dictionary<long, string> owners)
        {
            var map = new Dictionary<string, object>();
            if (owners != null)
            {
                foreach (var pair in owners)
                {
                    map[pair.Key.ToString(CultureInfo.InvariantCulture)] = pair.Value;
                }
            }

            return map;
        }

        private string NextSaveGeneration()
        {
            var path = ChannelFile(GenerationFile);
            ulong current = 0;
            string reason;
            var bytes = StagingFiles.ReadCapped(path, 4096, out reason);
            if (bytes != null)
            {
                var data = new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(
                    new UTF8Encoding(false).GetString(bytes));
                ulong.TryParse(Field(data, "generation"), NumberStyles.None, CultureInfo.InvariantCulture, out current);
            }

            var next = (current + 1).ToString(CultureInfo.InvariantCulture);
            StagingFiles.PublishReplace(
                path,
                new JavaScriptSerializer().Serialize(new Dictionary<string, object> { { "generation", next } }));
            return next;
        }

        private void LoadReceipt()
        {
            _pendingAcknowledge = null;
            _acknowledgeFinished = false;
            var path = ChannelFile(ReceiptFile);
            if (path == null || !File.Exists(path))
            {
                return;
            }

            string reason;
            var bytes = StagingFiles.ReadCapped(path, StagingFiles.MaxEnvelopeBytes, out reason);
            if (bytes == null)
            {
                Report("dest-error", "reason", "save-receipt-" + reason);
                return;
            }

            var receipt = new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(
                new UTF8Encoding(false, true).GetString(bytes));
            object acknowledge;
            if (receipt != null && receipt.TryGetValue("acknowledge", out acknowledge))
            {
                _pendingAcknowledge = acknowledge as Dictionary<string, object>;
            }

            var marker = ReadMarker(AcknowledgedFile);
            _acknowledgeFinished = marker != null;
            _acknowledgeAccepted = marker != null && Field(marker, "outcome") == BridgeOutcome.Accepted.ToString();
            var refused = _acknowledgeFinished ? null : ReadMarker(AckRefusedFile);
            if (refused != null)
            {
                // Refused before the restart: wait on the hold again, never resend.
                _ackRefused = true;
                _ackRefusedDetail = Field(refused, "detail");
            }
        }

        private Dictionary<string, object> ReadMarker(string file)
        {
            var path = ChannelFile(file);
            if (path == null || !File.Exists(path))
            {
                return null;
            }

            string reason;
            var bytes = StagingFiles.ReadCapped(path, StagingFiles.MaxEnvelopeBytes, out reason);
            try
            {
                return bytes == null
                    ? new Dictionary<string, object>()
                    : new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(new UTF8Encoding(false).GetString(bytes))
                      ?? new Dictionary<string, object>();
            }
            catch (ArgumentException)
            {
                return new Dictionary<string, object>();
            }
        }

        /// <summary>The proposal inside the stored acknowledge command, or null.</summary>
        private WireProposal AcknowledgeProposal()
        {
            var command = _pendingAcknowledge != null && _pendingAcknowledge.ContainsKey("command")
                ? _pendingAcknowledge["command"] as Dictionary<string, object>
                : null;
            var body = command != null && command.ContainsKey("acknowledge") ? command["acknowledge"] as Dictionary<string, object> : null;
            var proposal = body != null && body.ContainsKey("proposal") ? body["proposal"] as Dictionary<string, object> : null;
            return TransferWire.ProposalFromWire(proposal);
        }

        /// <summary>
        /// L1-21a: the refused acknowledgement ends without the owner's retry
        /// (an abandon, or a hold the Controller would not take). Settle as not
        /// acknowledged: the marker says Refused, never Accepted.
        /// </summary>
        private void FinishRefusedAcknowledge(string why)
        {
            _ackRefused = false;
            _acknowledgeFinished = true;
            _acknowledgeAccepted = false;
            var marker = new Dictionary<string, object>
            {
                { "requestId", Field(_pendingAcknowledge, "requestId") },
                { "outcome", BridgeOutcome.Refused.ToString() },
                { "error", _ackRefusedDetail },
                { "closedBy", why }
            };
            StagingFiles.PublishReplace(ChannelFile(AcknowledgedFile), new JavaScriptSerializer().Serialize(marker));
            Report("dest-ack-closed", "requestId", Field(_pendingAcknowledge, "requestId"), "why", why, "error", _ackRefusedDetail, "acknowledged", "false");
            InboundTerminal(SdkEvents.Aborted, "ack-refused:" + _ackRefusedDetail, null);
        }

        private void ProcessAcknowledge()
        {
            if (!Bridged || _pendingAcknowledge == null || _acknowledgeFinished || _faulted)
            {
                return;
            }

            if (_ackRefused)
            {
                // Never resent while refused: the owner's hold decides (ProcessHolds).
                if (_ackHoldRaised && !_holds.IsOpen(ReasonAckRefused))
                {
                    // The Controller would not take the hold: nothing to wait for.
                    FinishRefusedAcknowledge("hold-not-taken");
                }
                else if (!_ackHoldRaised)
                {
                    RaiseAckHold();
                }

                return;
            }

            if (_options.Fault == FaultAckNotSent)
            {
                _faulted = true;
                Report("dest-fault-ack-not-sent", "requestId", Field(_pendingAcknowledge, "requestId"));
                return;
            }

            var result = _options.Client.Post("/v1/authority/" + _options.LogicalGrid + "/commands", _pendingAcknowledge);
            var requestId = Field(_pendingAcknowledge, "requestId");
            if (_options.Fault == FaultAckReplyLost)
            {
                // The Controller answered; this process acts as if it never heard.
                _faulted = true;
                Report(
                    "dest-fault-ack-reply-lost",
                    "requestId", requestId,
                    "discardedStatus", Number(result.Status),
                    "discardedRevision", result.Field("revision"));
                return;
            }
            _ackTries++;
            if (result.Outcome == BridgeOutcome.Uncertain)
            {
                // Transient (no answer, 408, 429 or 5xx): the Controller may have
                // applied it. The next loop resends the same bytes; the store
                // replays instead of re-applying.
                Report("dest-ack-uncertain", "requestId", requestId, "status", Number(result.Status), "attempts", Number(result.Attempts),
                       "tries", Number(_ackTries), "retry", "true");
                return;
            }

            if (result.Outcome == BridgeOutcome.Refused)
            {
                // L1-21a: a definitive refusal is final for this ack. It is never
                // logged as acknowledged and never resent by itself: the owner
                // sees a hold, and its retry resends the same request.
                _ackRefused = true;
                _ackRefusedDetail = result.Field("error") + " (status " + Number(result.Status) + ")";
                StagingFiles.PublishReplace(
                    ChannelFile(AckRefusedFile),
                    new JavaScriptSerializer().Serialize(new Dictionary<string, object>
                    {
                        { "requestId", requestId },
                        { "status", result.Status },
                        { "error", result.Field("error") },
                        { "detail", _ackRefusedDetail }
                    }));
                Report("dest-ack-refused", "requestId", requestId, "status", Number(result.Status), "error", result.Field("error"),
                       "tries", Number(_ackTries), "final", "true", "acknowledged", "false");
                RaiseAckHold();
                return;
            }

            _acknowledgeFinished = true;
            _acknowledgeAccepted = true;
            var marker = new Dictionary<string, object>
            {
                { "requestId", requestId },
                { "status", result.Status },
                { "outcome", result.Outcome.ToString() },
                { "revision", result.Field("revision") },
                { "replayedRequest", result.Field("replayedRequest") },
                { "error", result.Field("error") }
            };
            StagingFiles.PublishReplace(ChannelFile(AcknowledgedFile), new JavaScriptSerializer().Serialize(marker));
            Report(
                "dest-acknowledged",
                "requestId", requestId,
                "status", Number(result.Status),
                "revision", result.Field("revision"),
                "replayedRequest", result.Field("replayedRequest"),
                "tries", Number(_ackTries));
            InboundTerminal(SdkEvents.Committed, "acknowledged", null);
        }

        private void RaiseAckHold()
        {
            var proposal = AcknowledgeProposal();
            if (proposal == null)
            {
                // No proposal to hold against (should not happen in bridge mode).
                FinishRefusedAcknowledge("no-proposal");
                return;
            }

            _holds.Raise(
                proposal,
                ReasonAckRefused,
                "The Controller refused this server's save acknowledgement: " + _ackRefusedDetail +
                ". The grid is saved here and the original stays fenced on the source. Retry resends the acknowledgement.",
                null);
            _ackHoldRaised = true;
            Report("dest-ack-held", "reason", ReasonAckRefused, "detail", _ackRefusedDetail);
        }

        /// <summary>
        /// The inbound transfer reached a terminal state: publish the SDK
        /// `transfer` event once for this channel (COMMANDS.md section 13).
        /// After a spawn the durable save receipt gives the ids, names and
        /// peer; before one (an abandoned hold) the proposal gives the peer.
        /// </summary>
        private void InboundTerminal(string outcome, string detail, WireProposal proposal)
        {
            Dictionary<string, object> receipt = null;
            var path = ChannelFile(ReceiptFile);
            string reason;
            var bytes = path == null || !File.Exists(path) ? null : StagingFiles.ReadCapped(path, StagingFiles.MaxEnvelopeBytes, out reason);
            if (bytes != null)
            {
                receipt = new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(new UTF8Encoding(false).GetString(bytes));
            }

            object value;
            var peer = proposal != null ? proposal.SourceNode : receipt != null ? Field(receipt, "peerNode") : string.Empty;
            var fields = SdkEvents.Transfer(
                "Heimdall.Native.Destination",
                proposal != null ? proposal.AttemptKey : _options.AttemptKey,
                SdkEvents.Inbound,
                peer,
                outcome,
                receipt != null && receipt.TryGetValue("members", out value) ? SdkEvents.Longs(value) : new long[0],
                receipt != null && receipt.TryGetValue("gridNames", out value) ? SdkEvents.Strings(value) : new string[0],
                new string[0],
                detail,
                SdkEvents.NowUnixMs());
            Report("dest-sdk-event", "outcome", outcome, "result", SdkEvents.PublishOnce(_options.Channel, fields));
        }

        /// <summary>
        /// F3: ask the Controller to grant this staged attempt by policy. It
        /// answers only for a boundary or gate attempt whose terms all hold; an
        /// operator move keeps waiting for the operator. Either way the next
        /// loop re-reads the row. Always "not finished".
        /// </summary>
        private bool AskAutoGrant(string name)
        {
                var auto = _options.Client.Post("/v1/authority/" + _options.LogicalGrid + "/auto-grant", new Dictionary<string, object>());
                if (auto.Outcome == BridgeOutcome.Accepted)
                {
                    var arrival = auto.Json != null && auto.Json.ContainsKey("arrival") ? auto.Json["arrival"] as System.Collections.IList : null;
                    if (arrival != null && arrival.Count == 3)
                    {
                        _autoArrival = new[]
                        {
                            Convert.ToDouble(arrival[0], CultureInfo.InvariantCulture),
                            Convert.ToDouble(arrival[1], CultureInfo.InvariantCulture),
                            Convert.ToDouble(arrival[2], CultureInfo.InvariantCulture)
                        };
                    }

                    Report("dest-auto-granted", "envelope", name, "trigger", auto.Field("trigger"), "revision", auto.Field("revision"),
                           "replayedRequest", auto.Field("replayedRequest"), "gate", auto.Field("gate"), "reservation", auto.Field("reservation"));
                    return false;
                }

                return Pending(name, "auto-grant-refused:" + auto.Field("error"), auto);
        }

        private bool Refuse(string name, string reason, params string[] pairs)
        {
            var all = new List<string> { "envelope", name, "reason", reason };
            all.AddRange(pairs);
            Report("dest-refused", all.ToArray());
            return true;
        }

        private bool Pending(string name, string reason, BridgeResult result)
        {
            string previous;
            if (!_pendingReported.TryGetValue(name, out previous) || previous != reason)
            {
                _pendingReported[name] = reason;
                Report(
                    "dest-pending",
                    "envelope", name,
                    "reason", reason,
                    "status", Number(result.Status),
                    "error", result.Field("error"));
            }

            return false;
        }

        private void Report(string eventName, params string[] pairs)
        {
            var sink = _options.Report;
            if (sink != null)
            {
                sink(eventName, pairs);
            }
        }

        private void Flush()
        {
            var flush = _options.Flush;
            if (flush != null)
            {
                flush();
            }
        }

        private static bool SameHex(string left, string right)
        {
            return string.Equals(left, right, StringComparison.OrdinalIgnoreCase);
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

        public static string Sha256Hex(byte[] content)
        {
            using (var sha = System.Security.Cryptography.SHA256.Create())
            {
                return TransferWire.Hex(sha.ComputeHash(content));
            }
        }
    }
}

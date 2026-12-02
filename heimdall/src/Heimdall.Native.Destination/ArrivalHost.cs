using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Reflection;
using System.Security.Cryptography;
using System.Text;
using System.Threading;
using Heimdall.Native.Shared;
using Heimdall.Native.Shared.Engine;
using Sandbox.Game.Entities.Character;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using VRage;
using VRage.Game;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRage.ObjectBuilders;
using VRage.Plugins;
using VRageMath;

namespace Heimdall.Native.Destination
{
    /// <summary>
    /// D4/L1: the receiving half of a live transfer.
    ///
    /// This assembly is deliberately not the source plugin. It cannot capture,
    /// export or choose a grid: it writes one request, watches its inbox, and
    /// accepts only an envelope whose bytes, block count and structure match
    /// what it can verify and whose committed activation grant names this
    /// attempt, this node and (in channel mode) this enrolled boot session.
    ///
    /// Game-thread rule (L1 slice B): every file and network operation runs on
    /// the <see cref="DestinationWorker"/> thread. The tick only takes a ready
    /// payload, deserializes and spawns it, hashes the live grid and observes
    /// saves. Report lines are queued and written by the worker.
    ///
    /// L1-14a: one host per arriving transfer (logical grid and attempt), each
    /// with its own channel folder, worker, claim and receipt. The plugin
    /// (<see cref="DestinationPlugin"/>) creates them from the Controller's
    /// arrivals list, or one host from the environment (the harness override,
    /// <c>HEIMDALL_DEST_LOGICAL_GRID</c>), exactly as before.
    /// </summary>
    public sealed class ArrivalHost : IDisposable
    {
        private const string ReportVariable = "HEIMDALL_DEST_REPORT";
        private const string ChannelVariable = "HEIMDALL_DEST_CHANNEL";
        private const string RequestGridVariable = "HEIMDALL_DEST_REQUEST_GRID";
        private const string ExpectVariable = "HEIMDALL_DEST_EXPECT_HASH";
        private const string VerifyVariable = "HEIMDALL_DEST_VERIFY_HASH";
        private const string VerifyIdVariable = "HEIMDALL_DEST_VERIFY_ID";
        private const string AfterVariable = "HEIMDALL_DEST_AFTER";
        private const string GrantVariable = "HEIMDALL_DEST_GRANT";
        private const string AttemptVariable = "HEIMDALL_DEST_ATTEMPT";
        private const string LogicalGridVariable = "HEIMDALL_DEST_LOGICAL_GRID";
        private const string NodeVariable = "HEIMDALL_DEST_NODE";
        private const string BridgeVariable = "HEIMDALL_BRIDGE_FILE";
        private const string FaultVariable = "HEIMDALL_DEST_FAULT";
        private const string LabSteamVariable = "HEIMDALL_LAB_STEAM_OWNER";
        private const double OffsetMetres = 5000;
        private const int MaxQueuedReportLines = 4096;

        private static readonly object _reportGate = new object();
        private static readonly object _reportFileGate = new object();
        private static readonly Queue<string> _reportLines = new Queue<string>();
        private static bool _labIdentityBound;
        private string _arrival = string.Empty;
        private string _report;
        private string _channel;
        private string _attempt;
        private string _logicalGrid;
        private string _node;
        private string _expect;
        private string _verifyHash;
        private long _verifyId;
        private long _after = 120;
        private long _updates;
        private bool _verified;
        private bool _readOnly;
        private DestinationWorker _worker;
        private BridgeCredential _credential;
        private DestinationOptions _options;
        private ActivationClaimStore _claims;
        private readonly List<string> _accepted = new List<string>();

        // Save observation for the one spawned grid (game thread + save callback).
        private readonly object _saveGate = new object();
        private ReadyActivation _spawned;
        private long _spawnedId;

        // L1-24 (CONCEALMENT.md 5.2): concealed groups near an arrival are
        // revealed before it is placed (an instant arrival), and the arriving
        // grid is leased from its spawn until its save receipt (DestinationSaved).
        // Without the concealment slot all of this is a no-op.
        internal const double ArrivalRevealMetres = 1000;
        private ConcealLeases _conceal;
        private long[] _concealSaved;
        private const string ConcealWatchVariable = "HEIMDALL_LAB_CONCEAL_WATCH";
        private const long ConcealWatchBeatMs = 60 * 1000;
        private bool _watchArrivals;
        private long[] _concealWatch;
        private bool _saveStartedAfterSpawn;
        private bool _saveReported;
        private MySession _hookedSession;
        private bool _savedHooked;
        private string _saveWorld;
        private DateTime _saveBeganUtc;

        // After a restart: the copy this destination saved, bound by entity id.
        private long _boundEntity;
        private string _boundStructure = string.Empty;
        private bool _boundVerified;
        private long[] _boundMembers;
        private readonly Dictionary<long, string> _boundOwners = new Dictionary<long, string>();

        /// <summary>
        /// The environment's host (harness override, legacy modes): every
        /// setting from the environment, exactly as the plugin always read it.
        /// </summary>
        public static ArrivalSettings FromEnvironment()
        {
            long after;
            long.TryParse(Environment.GetEnvironmentVariable(AfterVariable), out after);
            return new ArrivalSettings
            {
                Channel = Environment.GetEnvironmentVariable(ChannelVariable),
                Attempt = Environment.GetEnvironmentVariable(AttemptVariable) ?? string.Empty,
                LogicalGrid = Environment.GetEnvironmentVariable(LogicalGridVariable) ?? string.Empty,
                After = after <= 0 ? 120 : after,
                Harness = true
            };
        }

        public void Init(ArrivalSettings settings)
        {
            _report = Environment.GetEnvironmentVariable(ReportVariable);
            _arrival = settings.Key ?? string.Empty;
            _channel = settings.Channel;
            _attempt = settings.Attempt ?? string.Empty;
            _logicalGrid = settings.LogicalGrid ?? string.Empty;
            _node = Environment.GetEnvironmentVariable(NodeVariable) ?? string.Empty;
            long requestGrid = 0;
            _expect = string.Empty;
            _verifyHash = string.Empty;
            if (settings.Harness)
            {
                // Harness checks (expected hash, verify, the legacy request) belong
                // to the one environment host, never to a listed arrival.
                _expect = Environment.GetEnvironmentVariable(ExpectVariable) ?? string.Empty;
                _verifyHash = Environment.GetEnvironmentVariable(VerifyVariable) ?? string.Empty;
                long.TryParse(Environment.GetEnvironmentVariable(VerifyIdVariable), out _verifyId);
                long.TryParse(Environment.GetEnvironmentVariable(RequestGridVariable), out requestGrid);
            }

            _after = settings.After <= 0 ? 1 : settings.After;
            _conceal = new ConcealLeases("heimdall.destination", null, Write, null);
            // Lab only (9.3 item 4c evidence): HEIMDALL_LAB_CONCEAL_WATCH containing
            // "arrivals" logs this arrival's concealment state from its spawn.
            HashSet<string> watchWords;
            ConcealLeases.WatchIds(LabSwitch.Get(ConcealWatchVariable), out watchWords);
            _watchArrivals = watchWords.Contains("arrivals");

            // Channel mode when the host supplied a bridge file. A bridge file
            // that is set but unusable makes the plugin read-only: it is never a
            // reason to fall back to the grant file.
            var bridgePath = Environment.GetEnvironmentVariable(BridgeVariable);
            var bridgeReason = string.Empty;
            if (!string.IsNullOrEmpty(bridgePath))
            {
                _credential = BridgeCredential.Load(bridgePath, out bridgeReason);
                if (_credential == null ||
                    (_node.Length > 0 && !string.Equals(_node, _credential.Node, StringComparison.Ordinal)))
                {
                    bridgeReason = bridgeReason ?? "bridge-node-mismatch";
                    _credential = null;
                    _readOnly = true;
                }
                else
                {
                    _node = _credential.Node;
                }
            }

            _claims = new ActivationClaimStore(_channel, _attempt);
            _options = new DestinationOptions
            {
                Channel = _channel,
                AttemptKey = _attempt,
                LogicalGrid = _logicalGrid,
                Node = _node,
                LegacyGrantPath = _readOnly || _credential != null
                    ? null
                    : Environment.GetEnvironmentVariable(GrantVariable),
                RequestGrid = requestGrid,
                Report = Write,
                Flush = FlushReport,
                Fault = LabSwitch.Get(FaultVariable) ?? string.Empty,
                EngineSaving = SaveEvidence.Observable ? (Func<bool>)SaveEvidence.EngineSaving : null,
                AutoGrant = Environment.GetEnvironmentVariable("HEIMDALL_DEST_AUTO_GRANT") == "1",
                // L1-19: the world this boot loaded, to tell whether a claim
                // left by a crashed boot could be in it.
                WorldDirectory = MySession.Static != null ? MySession.Static.CurrentPath : null
            };
            LoadBinding();
            if (_credential != null)
            {
                // The client's stop handle belongs to the worker; it is set on Dispose.
                _options.Client = new BridgeClient(_credential, new HttpBridgeTransport(), null, 3, 250, 5000);
            }

            Write(
                "dest-init",
                "channel",
                _channel ?? string.Empty,
                "channelExists",
                !string.IsNullOrEmpty(_channel) && Directory.Exists(_channel) ? "true" : "false",
                "requestGrid",
                Number(requestGrid),
                "expected",
                _expect,
                "verify",
                _verifyHash,
                "verifyId",
                Number(_verifyId),
                "after",
                Number(_after),
                "mode",
                _readOnly ? "read-only" : _credential != null ? "channel" : "grant-file",
                "bridgeReason",
                bridgeReason ?? string.Empty,
                "session",
                _credential != null ? _credential.Session : string.Empty,
                "attempt",
                _attempt,
                "logicalGrid",
                _logicalGrid,
                "node",
                _node,
                "fault",
                _options.Fault,
                "saveStateObservable",
                SaveEvidence.Observable ? "true" : "false",
                "boundEntity",
                Number(_boundEntity),
                "shared",
                typeof(GridFingerprint).Assembly.Location,
                "loaded",
                LoadedHeimdallAssemblies());
        }

        /// <summary>The arrival key (logical grid and attempt), or empty for the environment host.</summary>
        public string Key
        {
            get { return _arrival; }
        }

        /// <summary>The acknowledge of this arrival's save landed.</summary>
        public bool Acknowledged
        {
            get { return _worker != null && _worker.Acknowledged; }
        }

        /// <summary>
        /// Game thread: nothing in flight here or in the worker (no group being
        /// checked, no spawned copy waiting for its save).
        /// </summary>
        public bool Settled
        {
            get
            {
                if (_worker == null || _pendingGroup != null)
                {
                    return false;
                }

                lock (_saveGate)
                {
                    if (_spawned != null && !_saveReported)
                    {
                        return false;
                    }
                }

                return _worker.Settled;
            }
        }

        public void Update()
        {
            _updates++;
            if (_updates < _after)
            {
                return;
            }

            if (_worker == null)
            {
                // Lab only, once per process however many hosts there are.
                if (!_labIdentityBound)
                {
                    _labIdentityBound = true;
                    LabIdentityHook();
                }

                if (_readOnly)
                {
                    _options.Client = null;
                    _options.LegacyGrantPath = null;
                }

                _worker = new DestinationWorker(_options, _claims);
                _worker.Start();
            }

            HookSaves();
            ConcealPass();
            if (_worker.TakeRearmSave())
            {
                // The operator released or retried a save hold: the next save
                // that begins with the copy present makes the receipt.
                lock (_saveGate)
                {
                    _saveReported = false;
                    _saveStartedAfterSpawn = false;
                }

                Write("dest-save-rearmed");
            }

            if (_pendingGroup != null)
            {
                try
                {
                    CheckGroup();
                }
                catch (Exception error)
                {
                    Write("dest-error", "reason", "group: " + Describe(error));
                }

                return;
            }

            // At most one spawn per frame.
            ReadyActivation ready;
            if (_worker.TryTakeReady(out ready))
            {
                try
                {
                    Spawn(ready);
                }
                catch (Exception error)
                {
                    Write("dest-error", "envelope", ready.Envelope, "reason", Describe(error));
                }
            }

            if (!_verified && _verifyHash.Length > 0 && _updates >= _after + 120)
            {
                _verified = true;
                VerifyPresent();
            }

            if (!_boundVerified && _boundEntity != 0 && _updates >= _after + 120)
            {
                _boundVerified = true;
                try
                {
                    VerifyBound();
                }
                catch (Exception error)
                {
                    Write("dest-error", "reason", "verify-bound: " + Describe(error));
                }
            }
        }

        /// <summary>Game thread: stop observing saves (before an off-thread dispose).</summary>
        public void DetachSaves()
        {
            if (_hookedSession != null)
            {
                _hookedSession.OnSavingCheckpoint -= OnSavingCheckpoint;
                _hookedSession = null;
            }

            if (_savedHooked)
            {
                MySession.OnSaved -= OnSaved;
                _savedHooked = false;
            }
        }

        public void Dispose()
        {
            DetachSaves();

            if (_worker != null)
            {
                _worker.Dispose();
            }
            else
            {
                FlushReport();
            }
        }

        /// <summary>
        /// Game thread. The bytes were hashed, checked against the committed
        /// grant and durably claimed by the worker; these exact bytes are
        /// deserialized here. A failure after the claim holds the attempt; it is
        /// never retried with a second spawn.
        /// </summary>
        private void Spawn(ReadyActivation ready)
        {
            if (ready.Subject == TransferPayload.SubjectCharacter)
            {
                SpawnCharacter(ready);
            }
            else if (ready.StructureScheme == GridFingerprint.StructureScheme)
            {
                SpawnGroup(ready);
            }
            else
            {
                SpawnLegacy(ready);
            }
        }

        private sealed class PendingGroup
        {
            public ReadyActivation Ready;
            public long[] Ids;
            public bool[] Added;
            public long QueuedAt;
            public long AllAddedAt = -1;
            public double DeserializeMs;
            public double BuilderStructureMs;
            public double QueueMs;
            public string BuilderStructure;
            public int Blocks;
            public int Waits;
            public string LastLive;
            public int Remapped;
            public int Unmapped;
            public List<Dictionary<string, object>> Passengers;
        }

        private PendingGroup _pendingGroup;
        private long[] _spawnedIds;

        /// <summary>
        /// Game thread. A channel transfer is one ship blueprint holding every
        /// member of the source's physical group. The builders must be the
        /// committed structure before anything spawns; ids are remapped as one
        /// collection so mechanical and connector links stay inside the group;
        /// members are built off-thread by the engine and added on the game
        /// thread. Acceptance waits for the live group, with its links attached,
        /// to show the same structure; a group that never does is closed.
        /// </summary>
        private void SpawnGroup(ReadyActivation ready)
        {
            var name = ready.Envelope;
            var watch = Stopwatch.StartNew();
            byte[] blueprintBytes;
            Dictionary<long, string> carried;
            string ignoredSubject;
            List<Dictionary<string, object>> passengers;
            if (!TransferPayload.TryUnwrap(ready.Payload, out blueprintBytes, out carried, out ignoredSubject, out passengers))
            {
                Write("dest-refused", "envelope", name, "reason", "deserialize-blueprint", "detail", "payload-header", "held", "true");
                _worker.RaiseHold(ready, "deserialize-blueprint", "payload-header");
                return;
            }

            ready.Owners = carried;
            MyObjectBuilder_Definitions definitions;
            ulong deserializedBytes;
            if (!MyObjectBuilderSerializer.DeserializePB(blueprintBytes, out definitions, out deserializedBytes) || definitions == null ||
                definitions.ShipBlueprints == null || definitions.ShipBlueprints.Length != 1 ||
                definitions.ShipBlueprints[0].CubeGrids == null || definitions.ShipBlueprints[0].CubeGrids.Length == 0)
            {
                Write("dest-refused", "envelope", name, "reason", "deserialize-blueprint", "held", "true");
                _worker.RaiseHold(ready, "deserialize-blueprint", string.Empty);
                return;
            }

            var grids = definitions.ShipBlueprints[0].CubeGrids;
            ready.GridNames = Array.ConvertAll(grids, g => g == null ? string.Empty : g.DisplayName ?? string.Empty);
            var deserializeMs = watch.Elapsed.TotalMilliseconds;
            var owners = ready.Owners ?? new Dictionary<long, string>();
            // The builders carry the source world's identities; the carried map
            // gives each its world-independent key, as the source computed it.
            var structure = GridFingerprint.Structure(EngineGridReader.FromBuilders(grids, id => SourceKey(owners, id)));
            if (!string.Equals(structure.Digest, ready.StructuralSha256, StringComparison.OrdinalIgnoreCase))
            {
                Write("dest-refused", "envelope", name, "reason", "builder-structure", "expected", ready.StructuralSha256, "actual", structure.Digest, "held", "true");
                _worker.RaiseHold(ready, "builder-structure", structure.Digest);
                return;
            }

            if (ready.DeclaredBlocks > 0 && structure.Blocks != ready.DeclaredBlocks)
            {
                Write("dest-refused", "envelope", name, "reason", "block-count", "expected", Number(ready.DeclaredBlocks), "actual", Number(structure.Blocks), "held", "true");
                _worker.RaiseHold(ready, "block-count", Number(structure.Blocks));
                return;
            }

            // Remap owners into this world: a player's blocks go to this world's
            // identity for the same Steam ID. An unknown player keeps the source
            // identity (its key still resolves through the carried map) until
            // player transfer (slice F) creates the identity.
            var remapped = 0;
            var unmapped = 0;
            var players = MyAPIGateway.Players;
            foreach (var grid in grids)
            {
                if (grid.CubeBlocks == null)
                {
                    continue;
                }

                foreach (var cube in grid.CubeBlocks)
                {
                    long local;
                    if (cube == null)
                    {
                        continue;
                    }

                    if (TryLocal(players, owners, cube.Owner, out local))
                    {
                        if (local != cube.Owner)
                        {
                            cube.Owner = local;
                            remapped++;
                        }
                    }
                    else if (cube.Owner != 0)
                    {
                        unmapped++;
                    }

                    if (TryLocal(players, owners, cube.BuiltBy, out local))
                    {
                        cube.BuiltBy = local;
                    }
                }
            }

            // F3: seated players. Each passenger's character is inside its
            // cockpit's builder; it gets this world's identity for its Steam ID
            // (created if needed) and a fresh entity ID. Seats are verified after
            // the group is accepted.
            var boundPassengers = 0;
            foreach (var grid in grids)
            {
                if (grid.CubeBlocks == null)
                {
                    continue;
                }

                foreach (var cube in grid.CubeBlocks)
                {
                    var cockpit = cube as Sandbox.Common.ObjectBuilders.MyObjectBuilder_Cockpit;
                    if (cockpit == null || cockpit.Pilot == null)
                    {
                        continue;
                    }

                    string key;
                    var source = cockpit.Pilot.OwningPlayerIdentityId ?? 0;
                    var steam = owners.TryGetValue(source, out key) ? TransferPayload.SteamOf(key) : 0UL;
                    string bindDetail;
                    var local = steam == 0 ? 0 : LabIdentity.Bind(steam, "heimdall-passenger", out bindDetail);
                    if (local == 0)
                    {
                        Write("dest-refused", "envelope", name, "reason", "passenger-identity", "identity", Number(source), "held", "true");
                        _worker.RaiseHold(ready, "passenger-identity", Number(source));
                        return;
                    }

                    cockpit.Pilot.OwningPlayerIdentityId = local;
                    cockpit.Pilot.EntityId = 0;
                    boundPassengers++;
                }
            }

            if (boundPassengers != passengers.Count)
            {
                Write("dest-refused", "envelope", name, "reason", "passenger-manifest", "manifest", Number(passengers.Count), "seated", Number(boundPassengers), "held", "true");
                _worker.RaiseHold(ready, "passenger-manifest", Number(boundPassengers));
                return;
            }

            // Move the whole group clear by one offset; relative poses stay.
            var entities = new List<MyObjectBuilder_EntityBase>();
            foreach (var grid in grids)
            {
                if (grid.PositionAndOrientation.HasValue)
                {
                    var pose = grid.PositionAndOrientation.Value;
                    pose.Position = pose.Position + new Vector3D(OffsetMetres, 0, 0);
                    grid.PositionAndOrientation = pose;
                }

                entities.Add(grid);
            }

            MyAPIGateway.Entities.RemapObjectBuilderCollection(entities);
            var pending = new PendingGroup
            {
                Ready = ready,
                Ids = new long[grids.Length],
                Added = new bool[grids.Length],
                QueuedAt = _updates,
                DeserializeMs = deserializeMs,
                BuilderStructureMs = structure.ElapsedMs,
                BuilderStructure = structure.Digest,
                Blocks = structure.Blocks,
                Remapped = remapped,
                Unmapped = unmapped,
                Passengers = passengers
            };
            for (var index = 0; index < grids.Length; index++)
            {
                pending.Ids[index] = grids[index].EntityId;
            }

            // Instant arrival: nothing concealed (physics off) may sit where the
            // group lands.
            foreach (var grid in grids)
            {
                RevealBefore(grid, "arrival");
            }

            var queueStart = watch.Elapsed.TotalMilliseconds;
            _pendingGroup = pending;
            for (var index = 0; index < grids.Length; index++)
            {
                var slot = index;
                MyAPIGateway.Entities.CreateFromObjectBuilderParallel(grids[index], true, delegate (IMyEntity added)
                {
                    lock (_saveGate)
                    {
                        pending.Added[slot] = true;
                    }
                });
            }

            pending.QueueMs = watch.Elapsed.TotalMilliseconds - queueStart;
            Write(
                "dest-spawn-queued",
                "envelope", name,
                "members", Number(grids.Length),
                "ids", JoinIds(pending.Ids),
                "blocks", Number(structure.Blocks),
                "links", Number(structure.Links),
                "deserializeMs", Ms(deserializeMs),
                "builderStructureMs", Ms(structure.ElapsedMs),
                "queueMs", Ms(pending.QueueMs),
                "warnings", string.Join("|", structure.Warnings.ToArray()));
        }

        /// <summary>Game thread, every frame while a group spawn is pending.</summary>
        private void CheckGroup()
        {
            var pending = _pendingGroup;
            bool all;
            lock (_saveGate)
            {
                all = Array.TrueForAll(pending.Added, added => added);
            }

            if (!all)
            {
                if (_updates - pending.QueuedAt > 3600)
                {
                    RefuseGroup(pending, "spawn-timeout", string.Empty);
                }

                return;
            }

            if (pending.AllAddedAt < 0)
            {
                pending.AllAddedAt = _updates;
                HoldArrival(pending.Ids);
            }

            var live = new List<IMyCubeGrid>();
            foreach (var id in pending.Ids)
            {
                IMyEntity entity;
                var grid = MyAPIGateway.Entities.TryGetEntityById(id, out entity) ? entity as IMyCubeGrid : null;
                if (grid == null || entity.Closed || entity.MarkedForClose)
                {
                    RefuseGroup(pending, "member-missing", Number(id));
                    return;
                }

                live.Add(grid);
            }

            var watch = Stopwatch.StartNew();
            var owners = pending.Ready.Owners ?? new Dictionary<long, string>();
            var structure = GridFingerprint.Structure(EngineGridReader.FromLive(live, id => LiveKey(owners, id)));
            var liveMs = watch.Elapsed.TotalMilliseconds;
            if (!string.Equals(structure.Digest, pending.Ready.StructuralSha256, StringComparison.OrdinalIgnoreCase))
            {
                // Links (piston and rotor tops, connectors) attach over a few
                // frames after the add. Wait a bounded time, then give up.
                pending.Waits++;
                pending.LastLive = structure.Digest;
                if (_updates - pending.AllAddedAt > 600)
                {
                    RefuseGroup(pending, "structure-hash", structure.Digest + " links=" + Number(structure.Links) + " external=" + Number(structure.ExternalLinks));
                }

                return;
            }

            string passengerDetail;
            if (!PassengersSeated(pending, live, out passengerDetail))
            {
                if (_updates - pending.AllAddedAt > 600)
                {
                    RefuseGroup(pending, "passengers", passengerDetail);
                }

                return;
            }

            _pendingGroup = null;
            lock (_saveGate)
            {
                _spawned = pending.Ready;
                _spawnedId = pending.Ids[0];
                _spawnedIds = pending.Ids;
                _saveStartedAfterSpawn = false;
                _saveReported = false;
            }

            _accepted.Add(structure.Digest);
            Write(
                "dest-accepted",
                "envelope", pending.Ready.Envelope,
                "requestId", pending.Ready.EnvelopeRequestId,
                "id", Number(pending.Ids[0]),
                "members", Number(pending.Ids.Length),
                "ids", JoinIds(pending.Ids),
                "blocks", Number(structure.Blocks),
                "links", Number(structure.Links),
                "externalLinks", Number(structure.ExternalLinks),
                "hash", structure.Digest,
                "builderStructure", pending.BuilderStructure,
                "payloadSha256", pending.Ready.PayloadSha256,
                "scheme", GridFingerprint.StructureScheme,
                "deserializeMs", Ms(pending.DeserializeMs),
                "builderStructureMs", Ms(pending.BuilderStructureMs),
                "queueMs", Ms(pending.QueueMs),
                "ownersRemapped", Number(pending.Remapped),
                "ownersUnmapped", Number(pending.Unmapped),
                "passengers", Number(pending.Passengers == null ? 0 : pending.Passengers.Count),
                "passengerSeats", passengerDetail,
                "framesToAdd", Number(pending.AllAddedAt - pending.QueuedAt),
                "framesToLinks", Number(_updates - pending.AllAddedAt),
                "liveStructureMs", Ms(liveMs),
                "grids", Number(GridCount()));
        }

        /// <summary>
        /// Every manifest entry has its player in the same seat (grid index and
        /// block position), bound to this world's identity for its Steam ID,
        /// carrying the same inventory. The detail names each seat.
        /// </summary>
        private static bool PassengersSeated(PendingGroup pending, List<IMyCubeGrid> live, out string detail)
        {
            var seats = new List<string>();
            detail = string.Empty;
            if (pending.Passengers == null)
            {
                return true;
            }

            foreach (var entry in pending.Passengers)
            {
                int index;
                object value;
                int.TryParse(entry.TryGetValue("grid", out value) ? Convert.ToString(value, CultureInfo.InvariantCulture) : "-1", out index);
                var seatText = entry.TryGetValue("seat", out value) ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
                var steam = entry.TryGetValue("steam", out value) ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
                var inventory = entry.TryGetValue("inventory", out value) ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
                var parts = seatText.Split(',');
                int x, y, z;
                if (index < 0 || index >= live.Count || parts.Length != 3 || !int.TryParse(parts[0], out x) || !int.TryParse(parts[1], out y) || !int.TryParse(parts[2], out z))
                {
                    detail = "bad-entry:" + seatText;
                    return false;
                }

                var block = live[index].GetCubeBlock(new Vector3I(x, y, z));
                var cockpit = block == null ? null : block.FatBlock as Sandbox.ModAPI.IMyCockpit;
                var pilot = cockpit == null ? null : cockpit.Pilot as MyCharacter;
                if (pilot == null)
                {
                    detail = "empty-seat:" + index + "@" + seatText;
                    return false;
                }

                var builder = pilot.GetObjectBuilder(false) as MyObjectBuilder_Character;
                var identity = builder != null && (builder.OwningPlayerIdentityId ?? 0) != 0 ? builder.OwningPlayerIdentityId.Value : pilot.GetPlayerIdentityId();
                var liveSteam = MyAPIGateway.Players.TryGetSteamId(identity).ToString(CultureInfo.InvariantCulture);
                var digest = CharacterReader.Fingerprint(builder, "steam:" + liveSteam).Digest;
                if (liveSteam != steam || digest != inventory)
                {
                    detail = "seat-mismatch:" + index + "@" + seatText + ";steam=" + liveSteam + ";inventory=" + (digest == inventory ? "same" : "differs");
                    return false;
                }

                seats.Add(index + "@" + seatText + "=steam:" + steam + "/identity:" + Number(identity));
            }

            detail = string.Join("|", seats.ToArray());
            return true;
        }

        /// <summary>
        /// Game thread, every update after the start delay: release the leases of
        /// a saved arrival, then take, retry and renew leases. No-op without the
        /// concealment slot.
        /// </summary>
        private void ConcealPass()
        {
            if (_conceal == null)
            {
                return;
            }

            try
            {
                long[] saved;
                lock (_saveGate)
                {
                    saved = _concealSaved;
                    _concealSaved = null;
                }

                if (saved != null)
                {
                    ReleaseArrival(saved, "saved");
                }

                if (_conceal.Count > 0)
                {
                    _conceal.Pump(IsLiveGrid, false);
                }

                if (_concealWatch != null && _concealWatch.Length > 0)
                {
                    _conceal.Watch(_concealWatch, IsLiveGrid, ConcealWatchBeatMs);
                }
            }
            catch (Exception error)
            {
                Write("conceal-error", "reason", Describe(error));
            }
        }

        /// <summary>Game thread: reveal concealed groups around where this builder will land.</summary>
        private void RevealBefore(MyObjectBuilder_EntityBase builder, string reason)
        {
            if (_conceal == null || builder == null || !builder.PositionAndOrientation.HasValue)
            {
                return;
            }

            try
            {
                var at = builder.PositionAndOrientation.Value.Position;
                _conceal.RevealNear(at.X, at.Y, at.Z, ArrivalRevealMetres, reason);
            }
            catch (Exception error)
            {
                Write("conceal-error", "reason", "reveal-near: " + Describe(error));
            }
        }

        /// <summary>Game thread: the arriving grids never conceal until their save receipt.</summary>
        private void HoldArrival(long[] ids)
        {
            if (_conceal == null || ids == null)
            {
                return;
            }

            try
            {
                if (_watchArrivals)
                {
                    // Lab evidence: this arrival's grids, from the spawn on.
                    _concealWatch = ids;
                }

                if (!_conceal.Present)
                {
                    return;
                }

                foreach (var id in ids)
                {
                    _conceal.Hold(id, "arrival", false, 0);
                }
            }
            catch (Exception error)
            {
                Write("conceal-error", "reason", "hold-arrival: " + Describe(error));
            }
        }

        private void ReleaseArrival(long[] ids, string why)
        {
            if (_conceal == null || ids == null)
            {
                return;
            }

            try
            {
                foreach (var id in ids)
                {
                    _conceal.Unwant(id, why);
                }
            }
            catch (Exception error)
            {
                Write("conceal-error", "reason", "release-arrival: " + Describe(error));
            }
        }

        private static bool IsLiveGrid(long entityId)
        {
            IMyEntity entity;
            return MyAPIGateway.Entities.TryGetEntityById(entityId, out entity) && entity is IMyCubeGrid &&
                   !entity.Closed && !entity.MarkedForClose;
        }

        /// <summary>The declared structure is the acceptance criterion: a group that does not match leaves.</summary>
        private void RefuseGroup(PendingGroup pending, string reason, string detail)
        {
            _pendingGroup = null;
            ReleaseArrival(pending.Ids, "refused");
            foreach (var id in pending.Ids)
            {
                IMyEntity entity;
                if (MyAPIGateway.Entities.TryGetEntityById(id, out entity) && entity != null && !entity.Closed)
                {
                    entity.Close();
                }
            }

            Write("dest-refused", "envelope", pending.Ready.Envelope, "reason", reason, "detail", detail ?? string.Empty,
                  "expected", pending.Ready.StructuralSha256, "removed", "true", "held", "true");
            _worker.RaiseHold(pending.Ready, reason, detail);
        }

        // --------------------------------------------------------------
        // F2: parked character arrival (--player-transfer; off by default)
        // --------------------------------------------------------------

        /// <summary>
        /// Game thread. The character arrives parked: bound to this world's
        /// identity for the same Steam ID (created if the player never joined
        /// here), at the source position plus the lab offset, unpiloted, with
        /// no velocity, and invulnerable while parked (a damage handler). It is
        /// accepted only when the live entity's inventory fingerprint equals
        /// the committed digest; otherwise it is closed and the attempt held.
        /// L1-22: an accepted character is recorded in the node's parked book
        /// (<see cref="ParkedKeeper"/>), so its protection survives a restart.
        /// The player taking it over on join is the client half (F0).
        /// </summary>
        private void SpawnCharacter(ReadyActivation ready)
        {
            var name = ready.Envelope;
            var watch = Stopwatch.StartNew();
            byte[] inner;
            Dictionary<long, string> carried;
            string subject;
            MyObjectBuilder_Character builder = null;
            ulong size;
            if (!TransferPayload.TryUnwrap(ready.Payload, out inner, out carried, out subject) || subject != TransferPayload.SubjectCharacter ||
                !MyObjectBuilderSerializer.DeserializePB(inner, out builder, out size) || builder == null)
            {
                Write("dest-refused", "envelope", name, "reason", "deserialize-character", "held", "true");
                _worker.RaiseHold(ready, "deserialize-character", string.Empty);
                return;
            }

            ready.Owners = carried;
            ulong steam = 0;
            long sourceIdentity = builder.OwningPlayerIdentityId ?? 0;
            string ownerKey;
            if (sourceIdentity != 0 && carried.TryGetValue(sourceIdentity, out ownerKey))
            {
                steam = TransferPayload.SteamOf(ownerKey);
            }
            else if (carried.Count == 1)
            {
                // The source carries exactly one owner for a character: its player.
                foreach (var pair in carried)
                {
                    sourceIdentity = pair.Key;
                    steam = TransferPayload.SteamOf(pair.Value);
                }
            }

            if (steam == 0)
            {
                Write("dest-refused", "envelope", name, "reason", "character-no-player", "identity", Number(sourceIdentity), "held", "true");
                _worker.RaiseHold(ready, "character-no-player", Number(sourceIdentity));
                return;
            }

            var key = "steam:" + steam.ToString(CultureInfo.InvariantCulture);
            var before = CharacterReader.Fingerprint(builder, key);
            if (!string.Equals(before.Digest, ready.StructuralSha256, StringComparison.OrdinalIgnoreCase))
            {
                Write("dest-refused", "envelope", name, "reason", "builder-structure", "expected", ready.StructuralSha256, "actual", before.Digest, "held", "true");
                _worker.RaiseHold(ready, "builder-structure", before.Digest);
                return;
            }

            // Identity: this world's identity for the Steam ID (F1's binder
            // creates and binds one if the player never joined here).
            string bindDetail;
            var playerName = ready.GridNames != null && ready.GridNames.Length > 0 && ready.GridNames[0].Length > 0 ? ready.GridNames[0] : "heimdall-player";
            var identity = LabIdentity.Bind(steam, playerName, out bindDetail);
            if (identity == 0)
            {
                Write("dest-refused", "envelope", name, "reason", "identity-bind", "detail", bindDetail, "held", "true");
                _worker.RaiseHold(ready, "identity-bind", bindDetail);
                return;
            }

            builder.OwningPlayerIdentityId = identity;
            builder.LinearVelocity = new SerializableVector3(0, 0, 0);
            builder.DampenersEnabled = true;
            var arrivalSource = "source-offset";
            if (builder.PositionAndOrientation.HasValue)
            {
                var pose = builder.PositionAndOrientation.Value;
                if (ready.Arrival != null)
                {
                    // F3: the auto-grant reserved this bubble (a gate's transform).
                    pose.Position = new Vector3D(ready.Arrival[0], ready.Arrival[1], ready.Arrival[2]);
                    arrivalSource = "reserved";
                }
                else
                {
                    pose.Position = pose.Position + new Vector3D(OffsetMetres, 0, 0);
                }

                builder.PositionAndOrientation = pose;
            }

            MyAPIGateway.Entities.RemapObjectBuilder(builder);
            var deserializeMs = watch.Elapsed.TotalMilliseconds;
            // Instant arrival. A character itself is never concealed, so no lease.
            RevealBefore(builder, "arrival-character");
            ParkedKeeper.HookDamage();
            var entity = MyAPIGateway.Entities.CreateFromObjectBuilderAndAdd(builder);
            var character = entity as MyCharacter;
            if (character == null)
            {
                if (entity != null)
                {
                    entity.Close();
                }

                Write("dest-refused", "envelope", name, "reason", "engine-returned-nothing", "subject", "character", "held", "true");
                _worker.RaiseHold(ready, "engine-returned-nothing", "character");
                return;
            }

            lock (ParkedKeeper.Protected)
            {
                ParkedKeeper.Protected.Add(character.EntityId);
            }

            var liveBuilder = character.GetObjectBuilder(false) as MyObjectBuilder_Character;
            var liveIdentity = liveBuilder != null && (liveBuilder.OwningPlayerIdentityId ?? 0) != 0 ? liveBuilder.OwningPlayerIdentityId.Value : character.GetPlayerIdentityId();
            var liveSteam = MyAPIGateway.Players.TryGetSteamId(liveIdentity);
            var live = CharacterReader.Fingerprint(liveBuilder, "steam:" + liveSteam.ToString(CultureInfo.InvariantCulture));
            if (!string.Equals(live.Digest, ready.StructuralSha256, StringComparison.OrdinalIgnoreCase))
            {
                lock (ParkedKeeper.Protected)
                {
                    ParkedKeeper.Protected.Remove(character.EntityId);
                }

                character.Close();
                Write("dest-refused", "envelope", name, "reason", "structure-hash", "subject", "character", "expected", ready.StructuralSha256,
                      "actual", live.Digest, "liveIdentity", Number(liveIdentity), "removed", "true", "held", "true");
                _worker.RaiseHold(ready, "structure-hash", live.Digest);
                return;
            }

            lock (_saveGate)
            {
                _spawned = ready;
                _spawnedId = character.EntityId;
                _spawnedIds = new[] { character.EntityId };
                _saveStartedAfterSpawn = false;
                _saveReported = false;
            }

            _accepted.Add(live.Digest);
            var keeper = ParkedKeeper.Current;
            var recorded = "no-book";
            if (keeper != null && _logicalGrid.Length > 0)
            {
                try
                {
                    keeper.Record(_logicalGrid, character, steam, identity, playerName, live.Digest);
                    recorded = "true";
                }
                catch (Exception error)
                {
                    recorded = "error: " + Describe(error);
                }
            }

            Write(
                "dest-accepted",
                "envelope", name,
                "requestId", ready.EnvelopeRequestId,
                "subject", "character",
                "parkedRecord", recorded,
                "id", Number(character.EntityId),
                "members", "1",
                "ids", Number(character.EntityId),
                "hash", live.Digest,
                "builderStructure", before.Digest,
                "payloadSha256", ready.PayloadSha256,
                "scheme", CharacterFingerprint.Scheme,
                "items", Number(live.Lines),
                "totalRaw", live.TotalRaw.ToString(CultureInfo.InvariantCulture),
                "steam", steam.ToString(CultureInfo.InvariantCulture),
                "sourceIdentity", Number(sourceIdentity),
                "identity", Number(identity),
                "identityBind", bindDetail,
                "liveIdentity", Number(liveIdentity),
                "controlled", MyAPIGateway.Players.GetPlayerControllingEntity(character) != null ? "true" : "false",
                "parked", "true",
                "arrivalSource", arrivalSource,
                "position", character.PositionComp.GetPosition().ToString(),
                "x", character.PositionComp.GetPosition().X.ToString("0.0", CultureInfo.InvariantCulture),
                "deserializeMs", Ms(deserializeMs));
        }

        /// <summary>The source's key for a source-world identity (from the carried map).</summary>
        private static string SourceKey(Dictionary<long, string> owners, long id)
        {
            string key;
            return owners.TryGetValue(id, out key) ? key : EngineGridReader.IdentityOwner(id);
        }

        /// <summary>
        /// A live owner's key in this world: a bound player is steam:&lt;id&gt;; an
        /// identity this world does not know falls back to the carried map.
        /// </summary>
        private static string LiveKey(Dictionary<long, string> owners, long id)
        {
            if (id == 0)
            {
                return "nobody";
            }

            var steam = MyAPIGateway.Players == null ? 0UL : MyAPIGateway.Players.TryGetSteamId(id);
            if (steam != 0)
            {
                return "steam:" + steam.ToString(CultureInfo.InvariantCulture);
            }

            return SourceKey(owners, id);
        }

        /// <summary>This world's identity for a source identity whose key is a player.</summary>
        private static bool TryLocal(VRage.Game.ModAPI.IMyPlayerCollection players, Dictionary<long, string> owners, long source, out long local)
        {
            local = source;
            string key;
            if (source == 0 || players == null || !owners.TryGetValue(source, out key))
            {
                return false;
            }

            var steam = TransferPayload.SteamOf(key);
            if (steam == 0)
            {
                return false;
            }

            var mapped = players.TryGetIdentityId(steam);
            if (mapped == 0)
            {
                return false;
            }

            local = mapped;
            return true;
        }

        /// <summary>Lab only: bind the lab Steam ID to an identity in this world (a different one than the source's).</summary>
        private void LabIdentityHook()
        {
            ulong steam;
            if (!ulong.TryParse(LabSwitch.Get(LabSteamVariable), out steam) || steam == 0)
            {
                return;
            }

            try
            {
                int skip;
                int.TryParse(LabSwitch.Get("HEIMDALL_LAB_SKIP_IDENTITIES"), out skip);
                for (var index = 0; index < skip && index < 16; index++)
                {
                    MySession.Static.Players.CreateNewIdentity("heimdall-lab-filler-" + index, null, null, false, false);
                }

                string detail;
                var identity = LabIdentity.Bind(steam, "heimdall-lab-player", out detail);
                Write("lab-identity", "steam", steam.ToString(CultureInfo.InvariantCulture), "identity", Number(identity), "detail", detail);
            }
            catch (Exception error)
            {
                Write("lab-identity", "error", Describe(error));
            }
        }

        private static string JoinIds(long[] ids)
        {
            return ids == null ? string.Empty : string.Join(",", Array.ConvertAll(ids, id => id.ToString(CultureInfo.InvariantCulture)));
        }

        /// <summary>Legacy single-grid v1 envelopes (the D4-style inbox harness).</summary>
        private void SpawnLegacy(ReadyActivation ready)
        {
            var name = ready.Envelope;
            var fingerprint = false;
            var watch = Stopwatch.StartNew();
            MyObjectBuilder_CubeGrid builder;
            ulong deserializedBytes;
            if (!MyObjectBuilderSerializer.DeserializePB(ready.Payload, out builder, out deserializedBytes) || builder == null)
            {
                Write("dest-refused", "envelope", name, "reason", "deserialize", "held", "true");
                return;
            }

            var deserializeMs = watch.Elapsed.TotalMilliseconds;
            var builderStructure = string.Empty;
            var builderStructureMs = 0.0;
            if (fingerprint)
            {
                // The bytes must be the declared structure before anything spawns.
                var structure = GridFingerprint.Structure(
                    EngineGridReader.FromBuilders(new[] { builder }, EngineGridReader.IdentityOwner));
                builderStructure = structure.Digest;
                builderStructureMs = structure.ElapsedMs;
                if (!string.Equals(builderStructure, ready.StructuralSha256, StringComparison.OrdinalIgnoreCase))
                {
                    Write(
                        "dest-refused",
                        "envelope", name,
                        "reason", "builder-structure",
                        "expected", ready.StructuralSha256,
                        "actual", builderStructure,
                        "held", "true");
                    return;
                }
            }

            var builderBlocks = builder.CubeBlocks == null ? 0 : builder.CubeBlocks.Count;
            if (ready.DeclaredBlocks > 0 && builderBlocks != ready.DeclaredBlocks)
            {
                Write(
                    "dest-refused",
                    "envelope",
                    name,
                    "reason",
                    "block-count",
                    "expected",
                    Number(ready.DeclaredBlocks),
                    "actual",
                    Number(builderBlocks),
                    "held",
                    "true");
                return;
            }

            builder.EntityId = 0;
            if (builder.CubeBlocks != null)
            {
                foreach (var cube in builder.CubeBlocks)
                {
                    if (cube != null)
                    {
                        cube.EntityId = 0;
                    }
                }
            }

            // A copy that lands on the original would be merged or rejected by the
            // engine; move it clear. The structure hash is in grid coordinates and
            // is unaffected.
            var placement = builder.PositionAndOrientation.GetValueOrDefault();
            placement.Position = placement.Position + new Vector3D(OffsetMetres, 0, 0);
            builder.PositionAndOrientation = placement;

            RevealBefore(builder, "arrival");
            var spawnStart = watch.Elapsed.TotalMilliseconds;
            var entity = MyAPIGateway.Entities.CreateFromObjectBuilderAndAdd(builder);
            var spawnMs = watch.Elapsed.TotalMilliseconds - spawnStart;
            var grid = entity as IMyCubeGrid;
            if (grid == null)
            {
                Write("dest-refused", "envelope", name, "reason", "engine-returned-nothing", "held", "true");
                return;
            }

            HoldArrival(new[] { grid.EntityId });

            var live = new List<IMySlimBlock>();
            grid.GetBlocks(live, null);
            var liveStructureMs = 0.0;
            string hash;
            if (fingerprint)
            {
                // Verification is bound to the entity the engine just returned,
                // never to "some grid with this hash" (the source world copy may
                // hold an identical grid).
                var structure = GridFingerprint.Structure(
                    EngineGridReader.FromLive(new[] { grid }, EngineGridReader.IdentityOwner));
                hash = structure.Digest;
                liveStructureMs = structure.ElapsedMs;
            }
            else
            {
                hash = StructureHash(grid, live);
            }
            if (!string.Equals(hash, ready.StructuralSha256, StringComparison.OrdinalIgnoreCase))
            {
                // The declared structure is the acceptance criterion: a copy that
                // does not match it must leave, not linger as a maybe.
                entity.Close();
                Write(
                    "dest-refused",
                    "envelope",
                    name,
                    "reason",
                    "structure-hash",
                    "expected",
                    ready.StructuralSha256,
                    "actual",
                    hash,
                    "blocks",
                    Number(live.Count),
                    "removed",
                    "true",
                    "held",
                    "true");
                return;
            }

            lock (_saveGate)
            {
                _spawned = ready;
                _spawnedId = entity.EntityId;
                _saveStartedAfterSpawn = false;
                _saveReported = false;
            }

            _accepted.Add(hash);
            Write(
                "dest-accepted",
                "envelope",
                name,
                "requestId",
                ready.EnvelopeRequestId,
                "id",
                Number(entity.EntityId),
                "blocks",
                Number(live.Count),
                "hash",
                hash,
                "payloadSha256",
                ready.PayloadSha256,
                "deserializedBytes",
                deserializedBytes.ToString(CultureInfo.InvariantCulture),
                "scheme",
                fingerprint ? GridFingerprint.StructureScheme : "legacy",
                "builderStructure",
                builderStructure,
                "deserializeMs",
                Ms(deserializeMs),
                "builderStructureMs",
                Ms(builderStructureMs),
                "spawnMs",
                Ms(spawnMs),
                "liveStructureMs",
                Ms(liveStructureMs),
                "grids",
                Number(GridCount()));
        }

        private static string Ms(double value)
        {
            return value.ToString("0.###", CultureInfo.InvariantCulture);
        }

        /// <summary>Init: the copy a previous boot saved (from the durable receipt).</summary>
        private void LoadBinding()
        {
            if (string.IsNullOrEmpty(_channel))
            {
                return;
            }

            try
            {
                var path = Path.Combine(_channel, DestinationWorker.ReceiptFile);
                if (!File.Exists(path))
                {
                    return;
                }

                var receipt = new System.Web.Script.Serialization.JavaScriptSerializer()
                    .Deserialize<Dictionary<string, object>>(File.ReadAllText(path));
                object value;
                if (receipt != null && receipt.TryGetValue("localEntity", out value))
                {
                    long.TryParse(Convert.ToString(value, CultureInfo.InvariantCulture), NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out _boundEntity);
                }

                if (receipt != null && receipt.TryGetValue("members", out value) && value is System.Collections.ArrayList)
                {
                    var members = new List<long>();
                    foreach (var item in (System.Collections.ArrayList)value)
                    {
                        long member;
                        if (long.TryParse(Convert.ToString(item, CultureInfo.InvariantCulture), NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out member))
                        {
                            members.Add(member);
                        }
                    }

                    _boundMembers = members.ToArray();
                }

                if (receipt != null && receipt.TryGetValue("owners", out value) && value is Dictionary<string, object>)
                {
                    foreach (var pair in (Dictionary<string, object>)value)
                    {
                        long identity;
                        if (long.TryParse(pair.Key, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out identity))
                        {
                            _boundOwners[identity] = Convert.ToString(pair.Value, CultureInfo.InvariantCulture);
                        }
                    }
                }

                if (receipt != null && receipt.TryGetValue("structuralSha256", out value))
                {
                    _boundStructure = Convert.ToString(value, CultureInfo.InvariantCulture) ?? string.Empty;
                }
            }
            catch (Exception error)
            {
                Write("dest-error", "reason", "receipt-binding: " + Describe(error));
            }
        }

        /// <summary>
        /// After a reload: the saved copy is exactly the entity the receipt names,
        /// with the committed structure, and no second copy of that structure was
        /// spawned (the count of grids with the digest is reported).
        /// </summary>
        private void VerifyBound()
        {
            IMyEntity entity;
            var grid = MyAPIGateway.Entities.TryGetEntityById(_boundEntity, out entity) ? entity as IMyCubeGrid : null;
            var digest = string.Empty;
            var blocks = 0;
            var watch = Stopwatch.StartNew();
            var members = _boundMembers ?? new[] { _boundEntity };
            var live = new List<IMyCubeGrid>();
            foreach (var memberId in members)
            {
                IMyEntity memberEntity;
                var member = MyAPIGateway.Entities.TryGetEntityById(memberId, out memberEntity) ? memberEntity as IMyCubeGrid : null;
                if (member != null && !memberEntity.Closed)
                {
                    live.Add(member);
                }
            }

            if (grid != null && live.Count == members.Length)
            {
                var structure = GridFingerprint.Structure(EngineGridReader.FromLive(live, id => LiveKey(_boundOwners, id)));
                digest = structure.Digest;
                blocks = members.Length == 1 ? structure.Blocks : 0;
            }

            var boundMs = watch.Elapsed.TotalMilliseconds;
            var sameStructure = 0;
            var sameStructureIds = new List<string>();
            var entities = new HashSet<IMyEntity>();
            MyAPIGateway.Entities.GetEntities(entities, candidate => candidate is IMyCubeGrid);
            var scanned = 0;
            foreach (var candidate in entities)
            {
                var other = candidate as IMyCubeGrid;
                if (other == null || candidate.Closed || candidate.MarkedForClose)
                {
                    continue;
                }

                var otherBlocks = new List<IMySlimBlock>();
                other.GetBlocks(otherBlocks, null);
                if (blocks == 0 || otherBlocks.Count != blocks)
                {
                    continue;
                }

                scanned++;
                var otherDigest = GridFingerprint.Structure(
                    EngineGridReader.FromLive(new[] { other }, EngineGridReader.IdentityOwner)).Digest;
                if (string.Equals(otherDigest, _boundStructure, StringComparison.OrdinalIgnoreCase))
                {
                    sameStructure++;
                    sameStructureIds.Add(Number(other.EntityId));
                }
            }

            Write(
                "dest-verify-bound",
                "entity", Number(_boundEntity),
                "present", grid != null ? "true" : "false",
                "members", Number(members.Length),
                "presentMembers", Number(live.Count),
                "structure", digest,
                "expected", _boundStructure,
                "match", grid != null && string.Equals(digest, _boundStructure, StringComparison.OrdinalIgnoreCase) ? "true" : "false",
                "blocks", Number(blocks),
                "boundMs", Ms(boundMs),
                "sameStructureGrids", Number(sameStructure),
                "sameStructureIds", string.Join(",", sameStructureIds.ToArray()),
                "scanned", Number(scanned),
                "grids", Number(GridCount()));
        }

        private void HookSaves()
        {
            if (!_savedHooked)
            {
                MySession.OnSaved += OnSaved;
                _savedHooked = true;
            }

            var session = MySession.Static;
            if (session != null && !ReferenceEquals(session, _hookedSession))
            {
                if (_hookedSession != null)
                {
                    _hookedSession.OnSavingCheckpoint -= OnSavingCheckpoint;
                }

                session.OnSavingCheckpoint += OnSavingCheckpoint;
                _hookedSession = session;
            }
        }

        /// <summary>
        /// A save is starting. It covers the spawned grid only if the grid exists
        /// now, after the spawn; a save already in progress at the spawn does not.
        /// </summary>
        private void OnSavingCheckpoint(MyObjectBuilder_Checkpoint checkpoint)
        {
            lock (_saveGate)
            {
                if (_spawned == null || _saveReported)
                {
                    return;
                }

                IMyEntity entity;
                if (MyAPIGateway.Entities.TryGetEntityById(_spawnedId, out entity) && entity != null &&
                    !entity.Closed && !entity.MarkedForClose)
                {
                    _saveStartedAfterSpawn = true;
                    _saveBeganUtc = DateTime.UtcNow;
                    _saveWorld = MySession.Static != null ? MySession.Static.CurrentPath : null;
                }
            }
        }

        /// <summary>The save completed: hand the receipt to the worker (no I/O here).</summary>
        private void OnSaved(bool success, string path)
        {
            ReadyActivation spawned = null;
            long id = 0;
            long[] ids = null;
            string world = null;
            var began = DateTime.MinValue;
            lock (_saveGate)
            {
                if (success && _spawned != null && _saveStartedAfterSpawn && !_saveReported)
                {
                    _saveReported = true;
                    spawned = _spawned;
                    id = _spawnedId;
                    ids = _spawnedIds ?? new[] { _spawnedId };
                    world = _saveWorld;
                    began = _saveBeganUtc;
                    // The arrival lease ends with the save (DestinationSaved);
                    // released on the game thread by ConcealPass.
                    if (_concealSaved == null)
                    {
                        _concealSaved = ids;
                    }
                    else
                    {
                        var both = new List<long>(_concealSaved);
                        both.AddRange(ids);
                        _concealSaved = both.ToArray();
                    }
                }
            }

            if (spawned != null && _worker != null)
            {
                // OnSaved fires when the snapshot is taken; the worker waits for
                // the world to be on disk before it writes any receipt.
                _worker.ReportSaved(spawned, id, ids, world, began);
                Write("dest-saved", "id", Number(id), "success", "true", "world", world ?? string.Empty, "engineSaving", SaveEvidence.EngineSaving() ? "true" : "false");
            }
        }

        /// <summary>
        /// After a save and reload the supervisor asks for the accepted structure
        /// by hash, not by entity id: a reload may renumber entities, but the
        /// structure it saved is the claim under test.
        /// </summary>
        private void VerifyPresent()
        {
            var entities = new HashSet<IMyEntity>();
            MyAPIGateway.Entities.GetEntities(entities, entity => entity is IMyCubeGrid);
            var hashes = new List<string>();
            long foundId = 0;
            var foundBlocks = 0;
            var found = false;
            IMyCubeGrid verifyGrid = null;
            foreach (var entity in entities)
            {
                var grid = entity as IMyCubeGrid;
                if (grid == null || entity.Closed || entity.MarkedForClose)
                {
                    continue;
                }

                if (_verifyId != 0 && grid.EntityId == _verifyId)
                {
                    verifyGrid = grid;
                }

                var blocks = new List<IMySlimBlock>();
                grid.GetBlocks(blocks, null);
                var hash = StructureHash(grid, blocks);
                if (hashes.Count < 4)
                {
                    hashes.Add(hash);
                }

                if (!found && string.Equals(hash, _verifyHash, StringComparison.Ordinal))
                {
                    found = true;
                    foundId = grid.EntityId;
                    foundBlocks = blocks.Count;
                }
            }

            // The source grid and an exact copy share a structure hash, so the
            // hash alone cannot tell them apart. The entity id can: report both.
            var idHash = string.Empty;
            var idBlocks = 0;
            if (verifyGrid != null)
            {
                var idBlocksList = new List<IMySlimBlock>();
                verifyGrid.GetBlocks(idBlocksList, null);
                idHash = StructureHash(verifyGrid, idBlocksList);
                idBlocks = idBlocksList.Count;
            }

            Write(
                "dest-verify",
                "expected",
                _verifyHash,
                "found",
                found ? "true" : "false",
                "id",
                Number(foundId),
                "blocks",
                Number(foundBlocks),
                "verifyId",
                Number(_verifyId),
                "idFound",
                verifyGrid != null ? "true" : "false",
                "idHash",
                idHash,
                "idBlocks",
                Number(idBlocks),
                "grids",
                Number(GridCount()),
                "sample",
                string.Join(",", hashes.ToArray()));
        }

        // ------------------------------------------------------------------
        // Structure identity: the same recipe the source used.
        // ------------------------------------------------------------------

        private static string StructureHash(IMyCubeGrid grid, List<IMySlimBlock> blocks)
        {
            var header = grid.GridSizeEnum.ToString() + "|" + (grid.IsStatic ? "1" : "0");
            var lines = new List<string>(blocks.Count);
            foreach (var block in blocks)
            {
                if (block == null)
                {
                    continue;
                }

                var subtype = block.BlockDefinition == null ? "?" : block.BlockDefinition.Id.SubtypeName;
                var orientation = block.Orientation;
                lines.Add(
                    block.Min.X.ToString(CultureInfo.InvariantCulture) + "," +
                    block.Min.Y.ToString(CultureInfo.InvariantCulture) + "," +
                    block.Min.Z.ToString(CultureInfo.InvariantCulture) + "|" +
                    subtype + "|" +
                    ((int)orientation.Forward).ToString(CultureInfo.InvariantCulture) + "," +
                    ((int)orientation.Up).ToString(CultureInfo.InvariantCulture));
            }

            lines.Sort(StringComparer.Ordinal);
            using (var sha = SHA256.Create())
            {
                return TransferWire.Hex(sha.ComputeHash(
                    new UTF8Encoding(false).GetBytes(header + "\n" + string.Join("\n", lines))));
            }
        }

        private static long GridCount()
        {
            var entities = new HashSet<IMyEntity>();
            MyAPIGateway.Entities.GetEntities(entities, entity => entity is IMyCubeGrid);
            long count = 0;
            foreach (var entity in entities)
            {
                if (entity is IMyCubeGrid && !entity.Closed && !entity.MarkedForClose)
                {
                    count++;
                }
            }

            return count;
        }

        private static string Number(long value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }

        /// <summary>
        /// The Heimdall assemblies this process actually loaded, not the files that
        /// happen to be on disk. A destination that also loaded the source would
        /// show it here.
        /// </summary>
        private static string LoadedHeimdallAssemblies()
        {
            var names = new List<string>();
            foreach (var assembly in AppDomain.CurrentDomain.GetAssemblies())
            {
                var name = assembly.GetName().Name;
                if (name != null && name.StartsWith("Heimdall.Native.", StringComparison.Ordinal))
                {
                    names.Add(name);
                }
            }

            names.Sort(StringComparer.Ordinal);
            return string.Join(",", names.ToArray());
        }

        private static string Describe(Exception error)
        {
            var real = error is TargetInvocationException && error.InnerException != null
                ? error.InnerException
                : error;
            return real.GetType().Name + ": " + real.Message;
        }

        /// <summary>The plugin's own lines (no arrival key), through the same queue.</summary>
        internal static void WritePlugin(string eventName, params string[] pairs)
        {
            PluginReporter.Write(eventName, pairs);
        }

        /// <summary>Background thread only: append the queued lines (file I/O).</summary>
        internal static void FlushPlugin()
        {
            PluginReporter.FlushReport();
        }

        private static readonly ArrivalHost PluginReporter = new ArrivalHost { _report = Environment.GetEnvironmentVariable(ReportVariable) };

        /// <summary>Queue a report line. Any thread; never touches the disk.</summary>
        private void Write(string eventName, params string[] pairs)
        {
            if (string.IsNullOrEmpty(_report))
            {
                return;
            }

            var thread = Thread.CurrentThread;
            var line = new StringBuilder(256);
            line.Append("{\"ts\":\"").Append(DateTime.UtcNow.ToString("o", CultureInfo.InvariantCulture));
            line.Append("\",\"event\":\"").Append(eventName).Append('"');
            line.Append(",\"thread\":").Append(thread.ManagedThreadId.ToString(CultureInfo.InvariantCulture));
            line.Append(",\"threadName\":\"").Append(Escape(thread.Name ?? string.Empty)).Append('"');
            if (_arrival.Length > 0)
            {
                line.Append(",\"arrival\":\"").Append(Escape(_arrival)).Append('"');
            }

            for (var i = 0; i + 1 < pairs.Length; i += 2)
            {
                line.Append(",\"").Append(Escape(pairs[i])).Append("\":\"")
                    .Append(Escape(pairs[i + 1] ?? string.Empty)).Append('"');
            }

            line.Append('}').Append("\r\n");
            lock (_reportGate)
            {
                if (_reportLines.Count < MaxQueuedReportLines)
                {
                    _reportLines.Enqueue(line.ToString());
                }
            }
        }

        /// <summary>Worker thread (or Dispose): append queued lines to the report file.</summary>
        private void FlushReport()
        {
            if (string.IsNullOrEmpty(_report))
            {
                return;
            }

            var text = new StringBuilder();
            lock (_reportGate)
            {
                while (_reportLines.Count > 0)
                {
                    text.Append(_reportLines.Dequeue());
                }
            }

            if (text.Length == 0)
            {
                return;
            }

            try
            {
                lock (_reportFileGate)
                {
                    File.AppendAllText(_report, text.ToString(), new UTF8Encoding(false));
                }
            }
            catch (IOException)
            {
            }
            catch (UnauthorizedAccessException)
            {
            }
        }

        private static string Escape(string value)
        {
            if (string.IsNullOrEmpty(value))
            {
                return string.Empty;
            }

            var escaped = new StringBuilder(value.Length + 8);
            foreach (var c in value)
            {
                switch (c)
                {
                    case '\\': escaped.Append("\\\\"); break;
                    case '"': escaped.Append("\\\""); break;
                    case '\r': break;
                    case '\n': break;
                    default: escaped.Append(c); break;
                }
            }

            return escaped.ToString();
        }
    }
}

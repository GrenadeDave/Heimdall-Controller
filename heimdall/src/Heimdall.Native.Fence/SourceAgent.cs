using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Text;
using System.Threading;
using Heimdall.Native.Destination;
using Heimdall.Native.Shared;
using Heimdall.Native.Shared.Engine;
using HarmonyLib;
using Sandbox.Game.Entities;
using Sandbox.Game.Entities.Character;
using Sandbox.Game.Entities.Cube;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using VRage.Game;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRage.ObjectBuilders;

namespace Heimdall.Native.Fence
{
    /// <summary>
    /// Channel mode of the Fence plugin: the source side of a joined transfer.
    ///
    /// The write gate refuses every <c>MyCubeGrid.AddBlock</c> and
    /// <c>RemoveBlock</c> on a fenced grid, from any thread. Fences come from the
    /// durable records the <see cref="SourceWorker"/> writes, and are engaged in
    /// Init on a restart, before the first tick. All I/O and HTTP run on the
    /// worker; the tick only snapshots a grid, closes a grid and observes saves.
    /// </summary>
    internal sealed class SourceAgent : IDisposable
    {
        private const string ChannelVariable = "HEIMDALL_FENCE_CHANNEL";
        private const string BridgeVariable = "HEIMDALL_BRIDGE_FILE";
        private const string ProbeVariable = "HEIMDALL_FENCE_PROBE";
        private const string AfterVariable = "HEIMDALL_FENCE_AFTER";
        private const string LabSteamVariable = "HEIMDALL_LAB_STEAM_OWNER";
        private const string LabGridVariable = "HEIMDALL_LAB_OWN_GRID";
        private const int MaxQueuedReportLines = 4096;


        private readonly string _report;
        private readonly object _reportGate = new object();
        private readonly Queue<string> _reportLines = new Queue<string>();
        private readonly object _saveGate = new object();
        private readonly Dictionary<string, long> _removedAwaitingSave = new Dictionary<string, long>(StringComparer.Ordinal);
        private readonly HashSet<string> _saveStarted = new HashSet<string>(StringComparer.Ordinal);
        private string _saveWorld;
        private DateTime _saveBeganUtc;

        private string _channel;
        private BridgeCredential _credential;
        private SourceWorker _worker;
        private bool _readOnly;
        private bool _probe;
        private bool _restartProbed;
        private long _after = 120;
        private long _updates;
        private MySession _hookedSession;
        private bool _savedHooked;

        // L1-24 (CONCEALMENT.md 5.2): a transfer source is leased and revealed
        // from the resolve (IntentRecorded) and held while fenced, so a fenced
        // original never conceals; the export waits until the group is settled.
        // Without the concealment slot all of this is a no-op.
        private const long TransferHoldMs = 10 * 60 * 1000;
        private const long SettleTimeoutMs = 30 * 1000;
        private const long TrackEveryUpdates = 60;
        private ConcealLeases _conceal;
        private SourceExportRequest _settling;
        private long _settlingSinceMs;
        // Lab only: the grids whose concealment state is logged (conceal-watch).
        internal const string ConcealWatchVariable = "HEIMDALL_LAB_CONCEAL_WATCH";
        internal const long ConcealWatchBeatMs = 60 * 1000;
        private long[] _concealWatch;
        private bool _concealWatchFenced;

        public SourceAgent(string report)
        {
            _report = report;
        }

        internal static void Engage(long entityId)
        {
            FenceGate.Engage(entityId);
        }

        internal static bool IsFenced(long entityId)
        {
            return FenceGate.IsFenced(entityId);
        }

        /// <summary>Init, on the loading thread: credential, durable fences, report.</summary>
        public void Init()
        {
            _channel = Environment.GetEnvironmentVariable(ChannelVariable);
            _probe = Environment.GetEnvironmentVariable(ProbeVariable) == "1";
            long after;
            if (long.TryParse(Environment.GetEnvironmentVariable(AfterVariable), out after) && after > 0)
            {
                _after = after;
            }

            var reason = string.Empty;
            var bridgePath = Environment.GetEnvironmentVariable(BridgeVariable);
            _credential = string.IsNullOrEmpty(bridgePath) ? null : BridgeCredential.Load(bridgePath, out reason);
            if (_credential == null || string.IsNullOrEmpty(_channel))
            {
                // Read-only: without a credential the source never proposes, but
                // durable fences still hold.
                _readOnly = true;
                reason = string.IsNullOrEmpty(_channel) ? "no-channel" : (reason ?? "bridge-unusable");
            }

            if (LabSwitch.On("HEIMDALL_LAB_SDK_SUBSCRIBE"))
            {
                Write("lab-sdk-subscribe", "registered", SdkEvents.LabSubscribe(Write) ? "true" : "false");
            }

            var fences = SourceWorker.DurableFences(_channel, Write);
            foreach (var entity in fences)
            {
                Engage(entity);
            }

            // The durable fences are leased on the first game-thread pass that
            // finds the slot, well inside concealment's 5-minute start delay.
            _conceal = new ConcealLeases("heimdall.fence", null, Write, null);
            // Lab only (9.3 item 4 evidence): HEIMDALL_LAB_CONCEAL_WATCH=<ids>[,fenced].
            var watchSpec = LabSwitch.Get(ConcealWatchVariable);
            if (!string.IsNullOrEmpty(watchSpec))
            {
                HashSet<string> words;
                _concealWatch = ConcealLeases.WatchIds(watchSpec, out words);
                _concealWatchFenced = words.Contains("fenced");
            }

            Write(
                "source-init",
                "mode", _readOnly ? "read-only" : "channel",
                "reason", reason ?? string.Empty,
                "channel", _channel ?? string.Empty,
                "node", _credential != null ? _credential.Node : string.Empty,
                "session", _credential != null ? _credential.Session : string.Empty,
                "durableFences", string.Join(",", fences.ConvertAll<string>(Number).ToArray()),
                "saveStateObservable", SaveEvidence.Observable ? "true" : "false",
                "watch", Environment.GetEnvironmentVariable("HEIMDALL_FENCE_WATCH") == "1" ? "true" : "false",
                "fingerprint", GridFingerprint.StructureScheme,
                "shared", typeof(GridFingerprint).Assembly.Location);
            FlushReport();
        }

        public void Update()
        {
            _updates++;
            // Before the read-only return: durable fences hold in read-only mode
            // too, and so do their leases.
            ConcealPass(_updates % TrackEveryUpdates == 1);
            if (_updates < _after || _readOnly)
            {
                return;
            }

            if (_worker == null)
            {
                LabOwnership();
                LabParkCharacter();
                ReportFenceStatus();
                _worker = new SourceWorker(new SourceOptions
                {
                    Channel = _channel,
                    Client = new BridgeClient(_credential, new HttpBridgeTransport(), null, 3, 250, 5000),
                    Engage = Engage,
                    Release = FenceGate.Release,
                    Report = Write,
                    Flush = FlushReport,
                    EngineSaving = SaveEvidence.Observable ? (Func<bool>)SaveEvidence.EngineSaving : null
                });
                _worker.Start();
                _watchClient = new BridgeClient(_credential, new HttpBridgeTransport(), null, 3, 250, 5000);
            }

            HookSaves();
            LabDriftReport();
            WatchBoundaries();

            SourceExportRequest resolve;
            if (_worker.TryTakeResolve(out resolve))
            {
                // L1-19: with the reason, so the worker can refuse once instead
                // of resolving forever.
                if (resolve.Subject == TransferPayload.SubjectCharacter)
                {
                    string reason;
                    resolve.Members = Parked(resolve.LocalEntity, out reason) == null ? null : new[] { resolve.LocalEntity };
                    resolve.Reason = reason;
                }
                else
                {
                    resolve.Members = GroupOf(resolve.LocalEntity);
                    resolve.Reason = resolve.Members == null ? "grid-missing" : string.Empty;
                    if (resolve.Members != null)
                    {
                        HoldSource(resolve);
                    }
                }
                _worker.CompleteResolve(resolve);
            }

            SourceExportRequest export = _settling;
            if (export != null || _worker.TryTakeExport(out export))
            {
                if (WaitForSettled(export))
                {
                    try
                    {
                        Snapshot(export);
                    }
                    catch (Exception error)
                    {
                        _worker.CompleteExport(new SourceExport { Key = export.Key, Detail = Describe(error) });
                    }
                }
            }

            SourceExportRequest rearm;
            if (_worker.TryTakeRearm(out rearm))
            {
                lock (_saveGate)
                {
                    _removedAwaitingSave[rearm.Key] = rearm.LocalEntity;
                    _saveStarted.Remove(rearm.Key);
                }

                Write("source-save-rearmed", "key", rearm.Key);
            }

            SourceExportRequest removal;
            if (_worker.TryTakeRemoval(out removal))
            {
                try
                {
                    Remove(removal);
                }
                catch (Exception error)
                {
                    Write("source-error", "key", removal.Key, "reason", "remove: " + Describe(error));
                }
            }
        }

        /// <summary>
        /// Lab only: bind the lab Steam ID to an identity in this world and make
        /// it own the given grid, before any transfer starts (nothing is fenced
        /// yet), so the owner map carries a real player.
        /// </summary>
        private void LabOwnership()
        {
            ulong steam;
            long gridId;
            if (!ulong.TryParse(LabSwitch.Get(LabSteamVariable), out steam) || steam == 0 ||
                !long.TryParse(LabSwitch.Get(LabGridVariable), out gridId))
            {
                return;
            }

            try
            {
                string detail;
                var identity = LabIdentity.Bind(steam, "heimdall-lab-player", out detail);
                IMyEntity entity;
                var grid = MyAPIGateway.Entities.TryGetEntityById(gridId, out entity) ? entity as IMyCubeGrid : null;
                var owned = 0;
                if (grid != null && identity != 0 && !IsFenced(gridId))
                {
                    grid.ChangeGridOwnership(identity, MyOwnershipShareModeEnum.None);
                    var blocks = new List<IMySlimBlock>();
                    grid.GetBlocks(blocks, null);
                    foreach (var block in blocks)
                    {
                        if (block.FatBlock != null && block.FatBlock.OwnerId == identity)
                        {
                            owned++;
                        }
                    }
                }

                Write("lab-owner", "steam", steam.ToString(CultureInfo.InvariantCulture), "identity", Number(identity), "detail", detail,
                      "grid", Number(gridId), "ownedBlocks", Number(owned), "steamOf", EngineGridReader.SteamOwner(identity));
            }
            catch (Exception error)
            {
                Write("lab-owner", "error", Describe(error));
            }
        }

        /// <summary>
        /// Lab only (F2, no client): HEIMDALL_LAB_PARK_CHARACTER=&lt;entity id&gt;
        /// creates the parked character a logged-off player leaves behind: an
        /// astronaut owned by the lab Steam ID's identity, controlled by nobody,
        /// 60 m from HEIMDALL_LAB_PARK_NEAR (a grid), carrying known items. It
        /// is created only if that entity id is free, so a restart (whose save
        /// holds the character, or no longer does after the move) never makes a
        /// second one.
        /// </summary>
        private void LabParkCharacter()
        {
            long id;
            ulong steam;
            if (!long.TryParse(LabSwitch.Get("HEIMDALL_LAB_PARK_CHARACTER"), out id) || id == 0 ||
                !ulong.TryParse(LabSwitch.Get(LabSteamVariable), out steam) || steam == 0)
            {
                return;
            }

            try
            {
                IMyEntity existing;
                if (MyAPIGateway.Entities.TryGetEntityById(id, out existing))
                {
                    Write("lab-park", "id", Number(id), "result", "exists", "type", existing == null ? string.Empty : existing.GetType().Name);
                    return;
                }

                if (File.Exists(Path.Combine(_channel ?? string.Empty, "lab-park-created.json")))
                {
                    // Created on an earlier boot and since moved away: never again.
                    Write("lab-park", "id", Number(id), "result", "already-created");
                    return;
                }

                string detail;
                var identity = LabIdentity.Bind(steam, "heimdall-lab-player", out detail);
                long near;
                var position = new VRageMath.Vector3D(0, 0, 0);
                IMyEntity anchor;
                if (long.TryParse(LabSwitch.Get("HEIMDALL_LAB_PARK_NEAR"), out near) &&
                    MyAPIGateway.Entities.TryGetEntityById(near, out anchor) && anchor != null)
                {
                    position = anchor.GetPosition() + new VRageMath.Vector3D(0, 60, 0);
                }

                // F3 lab mover: an absolute start (HEIMDALL_LAB_PARK_AT=x,y,z) and a
                // drift (HEIMDALL_LAB_PARK_VELOCITY=vx,vy,vz, dampeners off) carry the
                // unpiloted character across a sector boundary without a client.
                VRageMath.Vector3D at;
                if (TryVector(LabSwitch.Get("HEIMDALL_LAB_PARK_AT"), out at))
                {
                    position = at;
                }

                // F3 lab gate: HEIMDALL_LAB_GATE_BLOCK=<gridId>:<gateId> names the
                // grid's first terminal block "[gate:<gateId>]" and parks the
                // character 3 m from it, inside the gate's trigger distance.
                var gateSpec = (LabSwitch.Get("HEIMDALL_LAB_GATE_BLOCK") ?? string.Empty).Split(':');
                long gateGrid;
                IMyEntity gateEntity;
                if (gateSpec.Length == 2 && long.TryParse(gateSpec[0], out gateGrid) &&
                    MyAPIGateway.Entities.TryGetEntityById(gateGrid, out gateEntity) && gateEntity is IMyCubeGrid)
                {
                    var blocks = new List<IMySlimBlock>();
                    ((IMyCubeGrid)gateEntity).GetBlocks(blocks, b => b.FatBlock is Sandbox.ModAPI.IMyTerminalBlock);
                    if (blocks.Count > 0)
                    {
                        var terminal = (Sandbox.ModAPI.IMyTerminalBlock)blocks[0].FatBlock;
                        terminal.CustomName = "Heimdall gate [gate:" + gateSpec[1] + "]";
                        position = terminal.GetPosition() + new VRageMath.Vector3D(0, 3, 0);
                        Write("lab-gate", "grid", Number(gateGrid), "block", Number(terminal.EntityId), "name", terminal.CustomName,
                              "position", terminal.GetPosition().ToString());
                    }
                }

                VRageMath.Vector3D drift;
                var drifting = TryVector(LabSwitch.Get("HEIMDALL_LAB_PARK_VELOCITY"), out drift);
                var builder = MyObjectBuilderSerializer.CreateNewObject<MyObjectBuilder_Character>();
                builder.EntityId = id;
                builder.CharacterModel = "Default_Astronaut";
                builder.SubtypeName = "Default_Astronaut";
                builder.PersistentFlags = MyPersistentEntityFlags2.InScene | MyPersistentEntityFlags2.Enabled | MyPersistentEntityFlags2.CastShadows;
                builder.PositionAndOrientation = new VRage.MyPositionAndOrientation(position, VRageMath.Vector3.Forward, VRageMath.Vector3.Up);
                builder.OwningPlayerIdentityId = identity;
                builder.DampenersEnabled = !drifting;
                builder.JetpackEnabled = true;
                if (drifting)
                {
                    builder.LinearVelocity = new VRageMath.Vector3((float)drift.X, (float)drift.Y, (float)drift.Z);
                    _driftId = id;
                }
                builder.Inventory = new MyObjectBuilder_Inventory
                {
                    Items = new List<MyObjectBuilder_InventoryItem>
                    {
                        new MyObjectBuilder_InventoryItem { ItemId = 0, Amount = (VRage.MyFixedPoint)123.5m, PhysicalContent = MyObjectBuilderSerializer.CreateNewObject<MyObjectBuilder_Ore>("Iron") },
                        new MyObjectBuilder_InventoryItem { ItemId = 1, Amount = (VRage.MyFixedPoint)7, PhysicalContent = MyObjectBuilderSerializer.CreateNewObject<MyObjectBuilder_Component>("SteelPlate") }
                    }
                };
                var entity = MyAPIGateway.Entities.CreateFromObjectBuilderAndAdd(builder);
                var character = entity as MyCharacter;
                var liveBuilder = character == null ? null : character.GetObjectBuilder(false) as MyObjectBuilder_Character;
                var fingerprint = character == null ? null : CharacterReader.Fingerprint(liveBuilder, "steam:" + steam.ToString(CultureInfo.InvariantCulture));
                if (character != null && _channel != null)
                {
                    StagingFiles.PublishReplace(Path.Combine(_channel, "lab-park-created.json"), "{\"id\":\"" + Number(id) + "\"}");
                }

                // F3 lab passenger: HEIMDALL_LAB_SEAT_IN=<gridId> seats the
                // character in that grid's first cockpit (an offline player who
                // logged off in the seat).
                long seatGrid;
                IMyEntity seatEntity;
                if (character != null && long.TryParse(LabSwitch.Get("HEIMDALL_LAB_SEAT_IN"), out seatGrid) &&
                    MyAPIGateway.Entities.TryGetEntityById(seatGrid, out seatEntity) && seatEntity is IMyCubeGrid)
                {
                    var seats = new List<IMySlimBlock>();
                    ((IMyCubeGrid)seatEntity).GetBlocks(seats, b => b.FatBlock is Sandbox.Game.Entities.MyCockpit);
                    var cockpit = seats.Count == 0 ? null : (Sandbox.Game.Entities.MyCockpit)seats[0].FatBlock;
                    if (cockpit != null)
                    {
                        cockpit.AttachPilot(character, 0);
                    }

                    Write("lab-seat", "grid", Number(seatGrid), "cockpit", cockpit == null ? string.Empty : Number(cockpit.EntityId),
                          "seat", cockpit == null ? string.Empty : cockpit.Min.ToString(),
                          "pilot", cockpit == null || cockpit.Pilot == null ? string.Empty : Number(cockpit.Pilot.EntityId),
                          "seated", cockpit != null && cockpit.Pilot == character ? "true" : "false");
                }

                Write(
                    "lab-park",
                    "id", Number(id),
                    "result", character == null ? "not-a-character" : "created",
                    "liveId", character == null ? string.Empty : Number(character.EntityId),
                    "identity", Number(identity),
                    "bind", detail,
                    "liveIdentity", character == null ? string.Empty : Number(IdentityOf(character, liveBuilder)),
                    "controlled", character != null && MyAPIGateway.Players.GetPlayerControllingEntity(character) != null ? "true" : "false",
                    "items", fingerprint == null ? string.Empty : Number(fingerprint.Lines),
                    "digest", fingerprint == null ? string.Empty : fingerprint.Digest,
                    "position", position.ToString());
            }
            catch (Exception error)
            {
                Write("lab-park", "id", Number(id), "error", Describe(error));
            }
        }

        private long _driftId;

        /// <summary>Lab mover: the engine carries the builder's velocity; report where it is every 10 s.</summary>
        private void LabDriftReport()
        {
            IMyEntity entity;
            if (_driftId == 0 || !MyAPIGateway.Entities.TryGetEntityById(_driftId, out entity) || entity == null || entity.Closed)
            {
                return;
            }

            if (_updates % 600 == 0)
            {
                Write("lab-drift", "id", Number(_driftId), "position", entity.GetPosition().ToString());
            }
        }

        private static bool TryVector(string text, out VRageMath.Vector3D value)
        {
            value = VRageMath.Vector3D.Zero;
            var parts = (text ?? string.Empty).Split(',');
            double x, y, z;
            if (parts.Length != 3 ||
                !double.TryParse(parts[0], NumberStyles.Float, CultureInfo.InvariantCulture, out x) ||
                !double.TryParse(parts[1], NumberStyles.Float, CultureInfo.InvariantCulture, out y) ||
                !double.TryParse(parts[2], NumberStyles.Float, CultureInfo.InvariantCulture, out z))
            {
                return false;
            }

            value = new VRageMath.Vector3D(x, y, z);
            return true;
        }

        /// <summary>
        /// Game thread, every update. With the concealment slot loaded: every
        /// fenced grid is leased (open-ended, revealed) and released when its
        /// fence is; timed transfer holds expire; leases are renewed. Without
        /// the slot it does nothing.
        /// </summary>
        private void ConcealPass(bool track)
        {
            if (_conceal == null)
            {
                return;
            }

            try
            {
                if (!_conceal.Present)
                {
                    return;
                }

                if (track)
                {
                    _conceal.Track("fence", FenceGate.Fenced(), IsGrid);
                }

                _conceal.Pump(IsGrid, false);
                if (_concealWatch != null)
                {
                    var ids = new List<long>(_concealWatch);
                    if (_concealWatchFenced)
                    {
                        ids.AddRange(FenceGate.Fenced());
                    }

                    _conceal.Watch(ids, IsGrid, ConcealWatchBeatMs);
                }
            }
            catch (Exception error)
            {
                Write("conceal-error", "reason", Describe(error));
            }
        }

        /// <summary>
        /// Game thread, at the resolve (the row is IntentRecorded): lease and
        /// reveal the source group before anything is fenced or captured. A
        /// refused lease refuses the resolve, as a missing grid does.
        /// </summary>
        private void HoldSource(SourceExportRequest resolve)
        {
            if (_conceal == null || !_conceal.Present)
            {
                return;
            }

            var hold = _conceal.Hold(resolve.LocalEntity, "transfer", true, ConcealLeases.MonotonicMs() + TransferHoldMs);
            if (hold == ConcealHold.Refused)
            {
                _conceal.Unwant(resolve.LocalEntity, "refused");
                resolve.Members = null;
                resolve.Reason = "conceal-lease-refused";
            }
        }

        /// <summary>
        /// Game thread. True when the export may be captured now: no slot, a
        /// character, or every member settled (revealed and two update-100
        /// cycles run). Otherwise the export is kept and tried again next
        /// update; after 30 s it is refused, never captured unsettled.
        /// </summary>
        private bool WaitForSettled(SourceExportRequest export)
        {
            if (_conceal == null || export.Subject == TransferPayload.SubjectCharacter || !_conceal.Present)
            {
                _settling = null;
                return true;
            }

            var members = export.Members ?? new[] { export.LocalEntity };
            if (_conceal.Settled(members))
            {
                if (_settling != null)
                {
                    Write("source-conceal-settled", "key", export.Key, "waitedMs", Number(ConcealLeases.MonotonicMs() - _settlingSinceMs));
                }

                _settling = null;
                return true;
            }

            var now = ConcealLeases.MonotonicMs();
            if (_settling == null)
            {
                _settling = export;
                _settlingSinceMs = now;
                foreach (var id in members)
                {
                    // Make sure the group is leased and revealed (the lease from the
                    // resolve normally already did this).
                    _conceal.Hold(id, "transfer", true, now + TransferHoldMs);
                }

                Write("source-conceal-settling", "key", export.Key, "members", Number(members.Length));
                return false;
            }

            if (now - _settlingSinceMs > SettleTimeoutMs)
            {
                _settling = null;
                Write("source-conceal-unsettled", "key", export.Key, "waitedMs", Number(now - _settlingSinceMs));
                _worker.CompleteExport(new SourceExport { Key = export.Key, Detail = "conceal-not-settled" });
            }

            return false;
        }

        private static bool IsGrid(long entityId)
        {
            IMyEntity entity;
            return MyAPIGateway.Entities.TryGetEntityById(entityId, out entity) && entity is IMyCubeGrid &&
                   !entity.Closed && !entity.MarkedForClose;
        }

        /// <summary>Once, on the first worked tick: is each durably fenced grid in this world?</summary>
        private void ReportFenceStatus()
        {
            foreach (var entityId in SourceWorker.DurableFences(_channel, null))
            {
                IMyEntity entity;
                var present = MyAPIGateway.Entities.TryGetEntityById(entityId, out entity) && entity != null && !entity.Closed;
                var blocks = 0;
                var grid = present ? entity as IMyCubeGrid : null;
                if (grid != null)
                {
                    var list = new List<IMySlimBlock>();
                    grid.GetBlocks(list, null);
                    blocks = list.Count;
                }

                Write("source-fence-status", "grid", Number(entityId), "present", present ? "true" : "false", "blocks", Number(blocks));
                if (_probe && grid != null && !_restartProbed)
                {
                    // After a restart: the re-engaged fence must refuse writes
                    // before the worker has talked to the Controller at all.
                    _restartProbed = true;
                    Write("source-fence-probe", "grid", Number(entityId), "probe", ProbeFence(grid), "stage", "restart");
                }
            }
        }

        public void Dispose()
        {
            if (_hookedSession != null)
            {
                _hookedSession.OnSavingCheckpoint -= OnSavingCheckpoint;
            }

            if (_savedHooked)
            {
                MySession.OnSaved -= OnSaved;
            }

            if (_worker != null)
            {
                _worker.Dispose();
            }

            Write("source-stopped", "blockedFencedWrites", Number(FenceGate.BlockedTotal), "blockedByCategory", FenceGate.BlockedByCategory());
            FlushReport();
        }

        /// <summary>
        /// Game thread: the root's physical group (mechanical and connector
        /// links), root first, the rest by entity id. Null if the root is gone.
        /// </summary>
        private static long[] GroupOf(long root)
        {
            IMyEntity entity;
            var grid = MyAPIGateway.Entities.TryGetEntityById(root, out entity) ? entity as IMyCubeGrid : null;
            if (grid == null || entity.Closed || entity.MarkedForClose)
            {
                return null;
            }

            var group = new List<IMyCubeGrid>();
            MyAPIGateway.GridGroups.GetGroup(grid, GridLinkTypeEnum.Physical, group);
            var others = new List<long>();
            foreach (var member in group)
            {
                if (member != null && member.EntityId != root)
                {
                    others.Add(member.EntityId);
                }
            }

            others.Sort();
            others.Insert(0, root);
            return others.ToArray();
        }

        /// <summary>
        /// Game thread. Every member is fenced, so this snapshot is the last
        /// state any writer produced. The group must still be exactly the fenced
        /// set: a grid that docked or undocked since the fence refuses the export.
        /// Serialization and hashing run on the worker.
        /// </summary>
        private void Snapshot(SourceExportRequest request)
        {
            if (request.Subject == TransferPayload.SubjectCharacter)
            {
                SnapshotCharacter(request);
                return;
            }

            var watch = Stopwatch.StartNew();
            var now = GroupOf(request.LocalEntity);
            if (now == null)
            {
                _worker.CompleteExport(new SourceExport { Key = request.Key, Detail = "grid-missing" });
                return;
            }

            var fencedSet = new HashSet<long>(request.Members ?? new long[0]);
            if (now.Length != fencedSet.Count || !fencedSet.SetEquals(now))
            {
                _worker.CompleteExport(new SourceExport { Key = request.Key, Detail = "group-changed:" + string.Join(",", Array.ConvertAll(now, Number)) });
                return;
            }

            var builders = new List<MyObjectBuilder_CubeGrid>();
            IMyCubeGrid root = null;
            foreach (var id in now)
            {
                IMyEntity entity;
                var grid = MyAPIGateway.Entities.TryGetEntityById(id, out entity) ? entity as IMyCubeGrid : null;
                if (grid == null || !IsFenced(id))
                {
                    _worker.CompleteExport(new SourceExport { Key = request.Key, Detail = "member-not-fenced:" + Number(id) });
                    return;
                }

                if (root == null)
                {
                    root = grid;
                }

                var builder = entity.GetObjectBuilder(false) as MyObjectBuilder_CubeGrid;
                if (builder == null)
                {
                    _worker.CompleteExport(new SourceExport { Key = request.Key, Detail = "no-cube-grid-builder:" + Number(id) });
                    return;
                }

                builders.Add(builder);
            }

            var probe = _probe ? ProbeFence(root) : "off";
            if (_probe)
            {
                // The probe ran after the first snapshot; take the builders again
                // so the export is exactly the post-probe (still fenced) state.
                builders.Clear();
                foreach (var id in now)
                {
                    IMyEntity entity;
                    MyAPIGateway.Entities.TryGetEntityById(id, out entity);
                    builders.Add(entity.GetObjectBuilder(false) as MyObjectBuilder_CubeGrid);
                }
            }

            // World-independent owner keys, resolved here (Players is game-thread
            // state) for every owner and builder identity in the group.
            var owners = new Dictionary<long, string>();
            foreach (var builder in builders)
            {
                if (builder == null || builder.CubeBlocks == null)
                {
                    continue;
                }

                foreach (var cube in builder.CubeBlocks)
                {
                    if (cube == null)
                    {
                        continue;
                    }

                    if (!owners.ContainsKey(cube.Owner))
                    {
                        owners[cube.Owner] = EngineGridReader.SteamOwner(cube.Owner);
                    }

                    if (!owners.ContainsKey(cube.BuiltBy))
                    {
                        owners[cube.BuiltBy] = EngineGridReader.SteamOwner(cube.BuiltBy);
                    }
                }
            }

            // F3: seated characters are saved inside their cockpit's builder
            // (Pilot), so a grid export carries them. Only a ship-with-players
            // row may carry anyone; each passenger must be a player, whose key
            // joins the owner map, with a manifest entry the destination checks
            // seat by seat after the spawn.
            var passengers = new List<object>();
            for (var index = 0; index < builders.Count; index++)
            {
                var cubes = builders[index] == null ? null : builders[index].CubeBlocks;
                if (cubes == null)
                {
                    continue;
                }

                foreach (var cube in cubes)
                {
                    var cockpit = cube as Sandbox.Common.ObjectBuilders.MyObjectBuilder_Cockpit;
                    if (cockpit == null || cockpit.Pilot == null)
                    {
                        continue;
                    }

                    var identity = cockpit.Pilot.OwningPlayerIdentityId ?? 0;
                    var steam = identity == 0 ? 0UL : MyAPIGateway.Players.TryGetSteamId(identity);
                    if (request.Kind != "ship-with-players")
                    {
                        _worker.CompleteExport(new SourceExport { Key = request.Key, Detail = "occupied:" + request.Kind });
                        return;
                    }

                    if (steam == 0)
                    {
                        _worker.CompleteExport(new SourceExport { Key = request.Key, Detail = "passenger-no-player:" + Number(identity) });
                        return;
                    }

                    var passengerKey = "steam:" + steam.ToString(CultureInfo.InvariantCulture);
                    owners[identity] = passengerKey;
                    var seat = (VRageMath.Vector3I)cube.Min;
                    passengers.Add(new Dictionary<string, object>
                    {
                        { "grid", index },
                        { "seat", seat.X + "," + seat.Y + "," + seat.Z },
                        { "steam", steam.ToString(CultureInfo.InvariantCulture) },
                        { "sourceIdentity", Number(identity) },
                        { "inventory", CharacterReader.Fingerprint(cockpit.Pilot, passengerKey).Digest }
                    });
                }
            }

            if (request.Kind == "ship-with-players" && passengers.Count == 0)
            {
                // The row promises passengers; an empty ship is a plain grid move.
                Write("source-passengers", "key", request.Key, "count", "0", "note", "ship-with-players row carries no one");
            }

            var snapshotMs = watch.Elapsed.TotalMilliseconds;
            var thread = Thread.CurrentThread.ManagedThreadId;
            var channel = _channel;
            var key = request.Key;
            var name = root.DisplayName;
            var manifest = passengers.Count == 0 ? null : passengers.ToArray();
            Write("source-passengers", "key", request.Key, "count", Number(passengers.Count));
            _worker.Post(() => Serialize(key, builders, owners, name, channel, snapshotMs, thread, probe, manifest));
        }

        /// <summary>
        /// Lab only (HEIMDALL_FENCE_PROBE=1): one real write per fence category on
        /// the fenced grid, through the public API. Each must be refused (the
        /// category counter rises) and leave the observed value unchanged.
        /// Format: category:blocked=N,changed=0|...
        /// </summary>
        private static string ProbeFence(IMyCubeGrid grid)
        {
            var results = new List<string>();
            var blocks = new List<IMySlimBlock>();
            grid.GetBlocks(blocks, null);
            IMySlimBlock plain = null;
            Sandbox.ModAPI.IMyTerminalBlock terminal = null;
            VRage.Game.ModAPI.IMyInventory inventory = null;
            foreach (var block in blocks)
            {
                if (block == null || block.IsDestroyed) continue;
                if (plain == null && block.FatBlock == null) plain = block;
                var named = block.FatBlock as Sandbox.ModAPI.IMyTerminalBlock;
                if (terminal == null && named != null) terminal = named;
                var cargo = block.FatBlock as Sandbox.ModAPI.IMyCargoContainer;
                if (inventory == null && cargo != null) inventory = ((VRage.Game.ModAPI.IMyCubeBlock)cargo).GetInventory(0) as VRage.Game.ModAPI.IMyInventory;
            }

            if (plain == null)
            {
                return "no-plain-block";
            }

            Probe(results, "blocks", () => Count(grid), () => grid.RemoveBlock(plain, true));
            Probe(results, "damage", () => plain.Integrity, () => plain.DoDamage(50f, VRage.Utils.MyStringHash.GetOrCompute("Deformation"), true));
            Probe(results, "grind", () => plain.Integrity, () => plain.DecreaseMountLevel(1f, null, true));
            Probe(results, "paint", () => (double)plain.ColorMaskHSV.X * 1000 + plain.ColorMaskHSV.Y, () =>
                grid.ColorBlocks(plain.Position, plain.Position, new VRageMath.Vector3(
                    plain.ColorMaskHSV.X > 0.5f ? 0.1f : 0.9f, 0.2f, 0.3f)));
            if (terminal != null)
            {
                Probe(results, "terminal", () => (double)(terminal.CustomName ?? string.Empty).GetHashCode(), () => terminal.CustomName = "heimdall-fence-probe");
            }
            else
            {
                results.Add("terminal:skipped");
            }

            if (terminal != null)
            {
                // The server RPC a client property change arrives through,
                // invoked on the block's real property-sync group.
                Probe(results, "terminal-property", () => TerminalState(terminal), () => InvokePropertySync(terminal));
            }
            else
            {
                results.Add("terminal-property:skipped");
            }

            if (inventory != null)
            {
                Probe(results, "inventory", () => (double)inventory.CurrentMass, () =>
                    inventory.AddItems((VRage.MyFixedPoint)10, new VRage.Game.MyObjectBuilder_Ore { SubtypeName = "Stone" }));
            }
            else
            {
                results.Add("inventory:skipped");
            }

            return string.Join("|", results.ToArray());
        }

        private static double TerminalState(Sandbox.ModAPI.IMyTerminalBlock terminal)
        {
            var functional = terminal as Sandbox.ModAPI.IMyFunctionalBlock;
            return (double)(terminal.CustomName ?? string.Empty).GetHashCode() + (functional != null && functional.Enabled ? 0.5 : 0);
        }

        /// <summary>
        /// MyExternalReplicable.FindByObject(block).m_propertySync
        /// .SyncPropertyChanged_Implementation(0, 0, default): the fence must
        /// refuse it before the original reads anything.
        /// </summary>
        private static void InvokePropertySync(object block)
        {
            var assembly = typeof(Sandbox.Game.Entities.MyCubeGrid).Assembly;
            var replicableType = assembly.GetType("Sandbox.Game.Replication.MyExternalReplicable");
            var find = replicableType == null ? null : replicableType.GetMethod("FindByObject", System.Reflection.BindingFlags.Public | System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Static);
            var replicable = find == null ? null : find.Invoke(null, new[] { block });
            if (replicable == null)
            {
                throw new InvalidOperationException("no-replicable");
            }

            var field = replicable.GetType().GetField("m_propertySync", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Public);
            var group = field == null ? null : field.GetValue(replicable);
            if (group == null)
            {
                throw new InvalidOperationException("no-property-sync");
            }

            var method = group.GetType().GetMethod("SyncPropertyChanged_Implementation", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Public);
            var parameters = method.GetParameters();
            var arguments = new object[parameters.Length];
            arguments[0] = (byte)0;
            arguments[1] = 0.0;
            arguments[2] = Activator.CreateInstance(parameters[2].ParameterType);
            method.Invoke(group, arguments);
        }

        private static int Count(IMyCubeGrid grid)
        {
            var list = new List<IMySlimBlock>();
            grid.GetBlocks(list, null);
            return list.Count;
        }

        private static void Probe(List<string> results, string category, Func<double> observe, Action write)
        {
            try
            {
                var before = observe();
                var blockedBefore = FenceGate.BlockedIn(category);
                write();
                var after = observe();
                var blocked = FenceGate.BlockedIn(category) - blockedBefore;
                results.Add(category + ":blocked=" + Number(blocked) + ",changed=" + (Math.Abs(after - before) > 1e-9 ? "1" : "0"));
            }
            catch (Exception error)
            {
                results.Add(category + ":error=" + error.GetType().Name);
            }
        }

        /// <summary>
        /// Worker thread: SerializePB of the detached builders as one ship
        /// blueprint (the format L2's backup uses), then the v1 structure digest
        /// over every member in the fingerprint's canonical member order.
        /// </summary>
        private void Serialize(string key, List<MyObjectBuilder_CubeGrid> builders, Dictionary<long, string> owners, string name, string channel, double snapshotMs, int tickThread, string probe, object[] passengers)
        {
            var watch = Stopwatch.StartNew();
            var staging = Path.Combine(channel, "source", key, "snapshot.part.pb");
            Directory.CreateDirectory(Path.GetDirectoryName(staging));
            var definitions = MyObjectBuilderSerializer.CreateNewObject<MyObjectBuilder_Definitions>();
            var blueprint = MyObjectBuilderSerializer.CreateNewObject<MyObjectBuilder_ShipBlueprintDefinition>();
            blueprint.Id = new SerializableDefinitionId(new MyObjectBuilderType(typeof(MyObjectBuilder_ShipBlueprintDefinition)), "heimdall-transfer-" + key);
            blueprint.DisplayName = name ?? string.Empty;
            blueprint.CubeGrids = builders.ToArray();
            definitions.ShipBlueprints = new[] { blueprint };
            ulong bytes;
            if (!MyObjectBuilderSerializer.SerializePB(staging, false, definitions, out bytes))
            {
                _worker.CompleteExport(new SourceExport { Key = key, Detail = "serialize-failed" });
                return;
            }

            var payload = TransferPayload.Wrap(File.ReadAllBytes(staging), owners, null, passengers);
            File.Delete(staging);
            var serializeMs = watch.Elapsed.TotalMilliseconds;
            Func<long, string> owner = id =>
            {
                string mapped;
                return owners.TryGetValue(id, out mapped) ? mapped : EngineGridReader.IdentityOwner(id);
            };
            var structure = GridFingerprint.Structure(EngineGridReader.FromBuilders(builders, owner));
            var players = 0;
            foreach (var value in owners.Values)
            {
                if (value.StartsWith("steam:", StringComparison.Ordinal))
                {
                    players++;
                }
            }
            _worker.CompleteExport(new SourceExport
            {
                Key = key,
                Payload = payload,
                StructureSha256 = structure.Digest,
                StructureScheme = GridFingerprint.StructureScheme,
                Blocks = structure.Blocks,
                GridNames = builders.ConvertAll(b => b == null ? string.Empty : b.DisplayName ?? string.Empty).ToArray(),
                Detail ="snapshotMs=" + snapshotMs.ToString("0.###", CultureInfo.InvariantCulture) +
                         ";serializeMs=" + serializeMs.ToString("0.###", CultureInfo.InvariantCulture) +
                         ";structureMs=" + structure.ElapsedMs.ToString("0.###", CultureInfo.InvariantCulture) +
                         ";grids=" + structure.Grids.ToString(CultureInfo.InvariantCulture) +
                         ";links=" + structure.Links.ToString(CultureInfo.InvariantCulture) +
                         ";externalLinks=" + structure.ExternalLinks.ToString(CultureInfo.InvariantCulture) +
                         ";tickThread=" + tickThread.ToString(CultureInfo.InvariantCulture) +
                         ";workerThread=" + Thread.CurrentThread.ManagedThreadId.ToString(CultureInfo.InvariantCulture) +
                         ";probe=" + probe +
                         ";owners=" + owners.Count.ToString(CultureInfo.InvariantCulture) +
                         ";playerOwners=" + players.ToString(CultureInfo.InvariantCulture) +
                         ";warnings=" + string.Join("|", structure.Warnings.ToArray())
            });
        }

        // --------------------------------------------------------------
        // F3: the boundary watcher (HEIMDALL_FENCE_WATCH=1; the Controller
        // answers only with --player-transfer)
        // --------------------------------------------------------------

        private const int WatchEveryTicks = 30;
        private readonly HashSet<long> _watchInFlight = new HashSet<long>();
        private readonly object _watchGate = new object();
        private bool _watchBusy;
        private BridgeClient _watchClient;

        /// <summary>
        /// Game thread, every <see cref="WatchEveryTicks"/> ticks: sample the
        /// characters worth watching. Online players' controlled characters
        /// are sampled always; with HEIMDALL_LAB_WATCH_PARKED=1 also every
        /// parked character whose identity has a Steam ID (the lab's scripted
        /// mover, no client). The Controller's per-entity tracker debounces;
        /// this only collects points.
        /// </summary>
        private void WatchBoundaries()
        {
            if (Environment.GetEnvironmentVariable("HEIMDALL_FENCE_WATCH") != "1" || _updates % WatchEveryTicks != 0)
            {
                return;
            }

            // L1-17: players the Controller sent home (game thread).
            HandleStrays();

            lock (_watchGate)
            {
                if (_watchBusy)
                {
                    return;
                }
            }

            var samples = new List<KeyValuePair<long, KeyValuePair<ulong, VRageMath.Vector3D>>>();
            var parked = LabSwitch.On("HEIMDALL_LAB_WATCH_PARKED");
            var entities = new HashSet<IMyEntity>();
            MyAPIGateway.Entities.GetEntities(entities, e => e is MyCharacter);
            foreach (var entity in entities)
            {
                var character = (MyCharacter)entity;
                if (character.Closed || character.MarkedForClose || character.IsDead || IsFenced(character.EntityId))
                {
                    continue;
                }

                var controlled = MyAPIGateway.Players.GetPlayerControllingEntity(entity) != null;
                if (!controlled && !parked)
                {
                    continue;
                }

                // An unpiloted character reports no player identity of its own;
                // its builder's owning identity is the player's (as in F2).
                var identity = character.GetPlayerIdentityId();
                if (identity == 0)
                {
                    identity = IdentityOf(character, character.GetObjectBuilder(false) as MyObjectBuilder_Character);
                }

                var steam = identity == 0 ? 0UL : MyAPIGateway.Players.TryGetSteamId(identity);
                if (steam == 0)
                {
                    continue;
                }

                samples.Add(new KeyValuePair<long, KeyValuePair<ulong, VRageMath.Vector3D>>(
                    character.EntityId, new KeyValuePair<ulong, VRageMath.Vector3D>(steam, entity.GetPosition())));
            }

            if (samples.Count != _lastSampleCount)
            {
                _lastSampleCount = samples.Count;
                Write("watch-samples", "count", Number(samples.Count), "characters", Number(entities.Count));
            }

            // L1-16: register the players on this node first (queued ahead of
            // the crossings, so a new player's row exists before it is read).
            RegisterJoinedPlayers(samples);

            if (samples.Count == 0)
            {
                return;
            }

            // Gates: a terminal block whose name holds "[gate:<id>]" sends an
            // entity that comes within GateTriggerMetres of it through that
            // operator-configured gate. Rescanned every 5 s.
            if (_updates - _gatesScannedAt >= 300 || _gatesScannedAt == 0)
            {
                ScanGates();
            }

            var nearGates = new List<KeyValuePair<long, KeyValuePair<string, VRageMath.Vector3D>>>();
            foreach (var sample in samples)
            {
                foreach (var gate in _gateBlocks)
                {
                    if (VRageMath.Vector3D.Distance(gate.Value, sample.Value.Value) <= GateTriggerMetres)
                    {
                        nearGates.Add(new KeyValuePair<long, KeyValuePair<string, VRageMath.Vector3D>>(
                            sample.Key, new KeyValuePair<string, VRageMath.Vector3D>(gate.Key, sample.Value.Value)));
                        break;
                    }
                }
            }

            lock (_watchGate)
            {
                _watchBusy = true;
            }

            _worker.Post(() =>
            {
                try
                {
                    GateRequests(nearGates, samples);
                }
                catch (Exception error)
                {
                    Write("watch-error", "reason", "gate: " + Describe(error));
                }

                // Clears the busy flag in its finally.
                ObserveAndRequest(samples);
            });
        }

        // --------------------------------------------------------------
        // L1-16: automatic player registration (with the watcher, so only
        // when player transfer is on)
        // --------------------------------------------------------------

        /// <summary>Most Steam IDs in one registration call (the Controller's limit).</summary>
        private const int RegisterBatch = 64;

        /// <summary>Steam IDs the Controller answered for in this boot (guarded by <see cref="_watchGate"/>).</summary>
        private readonly HashSet<ulong> _registered = new HashSet<ulong>();
        private bool _registerBusy;

        /// <summary>
        /// Game thread: every online player (not a bot) the Controller hasn't
        /// answered for in this boot, plus, in the lab only, the parked
        /// characters the watcher samples (HEIMDALL_LAB_WATCH_PARKED stands in
        /// for a joined client). The worker posts them.
        /// </summary>
        private void RegisterJoinedPlayers(List<KeyValuePair<long, KeyValuePair<ulong, VRageMath.Vector3D>>> samples)
        {
            var pending = new List<ulong>();
            var players = new List<IMyPlayer>();
            MyAPIGateway.Players.GetPlayers(players);
            var online = new HashSet<ulong>();
            foreach (var player in players)
            {
                if (player != null && !player.IsBot && player.SteamUserId != 0)
                {
                    online.Add(player.SteamUserId);
                }
            }

            foreach (var sample in samples)
            {
                online.Add(sample.Value.Key);
            }

            // L1-17: a player seen for the first time in this session: the
            // characters they already have here are theirs to keep; anything
            // newer is the fresh character a stray would leave behind. In the
            // lab (HEIMDALL_LAB_STRAY_FRESH) the parked stand-in counts as fresh.
            var fresh = LabSwitch.On("HEIMDALL_LAB_STRAY_FRESH");
            foreach (var steam in online)
            {
                bool known;
                lock (_watchGate)
                {
                    known = _joinCharacters.ContainsKey(steam);
                }

                if (!known)
                {
                    var atJoin = fresh ? new HashSet<long>() : CharactersOf(steam);
                    lock (_watchGate)
                    {
                        _joinCharacters[steam] = atJoin;
                    }
                }
            }

            lock (_watchGate)
            {
                // A player who left is asked about again when they come back.
                _registered.RemoveWhere(steam => !online.Contains(steam));
                foreach (var gone in new List<ulong>(_joinCharacters.Keys))
                {
                    if (!online.Contains(gone) && !_strayCleanup.ContainsKey(gone))
                    {
                        _joinCharacters.Remove(gone);
                    }
                }

                if (_registerBusy)
                {
                    return;
                }

                foreach (var player in players)
                {
                    if (player != null && !player.IsBot)
                    {
                        AddPending(pending, player.SteamUserId);
                    }
                }

                foreach (var sample in samples)
                {
                    AddPending(pending, sample.Value.Key);
                }

                if (pending.Count == 0)
                {
                    return;
                }

                _registerBusy = true;
            }

            _worker.Post(() => RegisterPlayers(pending));
        }

        /// <summary>L9-02 #3: a player the Controller answered `not-present` is asked again after this many ticks (about 5 s).</summary>
        private const int NotPresentRetryTicks = 300;

        /// <summary>Steam ID → the tick before which it isn't asked again (guarded by <see cref="_watchGate"/>).</summary>
        private readonly Dictionary<ulong, long> _notPresent = new Dictionary<ulong, long>();

        /// <summary>Caller holds <see cref="_watchGate"/>.</summary>
        private void AddPending(List<ulong> pending, ulong steam)
        {
            long until;
            if (_notPresent.TryGetValue(steam, out until) && _updates < until)
            {
                return;
            }

            if (steam != 0 && pending.Count < RegisterBatch && !_registered.Contains(steam) && !pending.Contains(steam))
            {
                pending.Add(steam);
            }
        }

        /// <summary>
        /// Worker thread: <c>POST /v1/players/register</c>. A player without a
        /// row gets one owned by this node; an existing row is never changed.
        /// A failed call (a busy Controller, a 504 after the write) is sent
        /// again on a later tick and replays: the Controller is idempotent per
        /// Steam ID.
        /// </summary>
        private void RegisterPlayers(List<ulong> pending)
        {
            try
            {
                var steams = pending.ConvertAll(steam => (object)steam.ToString(CultureInfo.InvariantCulture)).ToArray();
                var result = _watchClient.Post("/v1/players/register", new Dictionary<string, object>
                {
                    { "schema", "heimdall.player-register.v1" },
                    { "players", steams }
                });
                if (result.Outcome != BridgeOutcome.Accepted || result.Json == null)
                {
                    Write("player-register-failed", "count", Number(pending.Count), "status", Number(result.Status), "error", result.Field("error"));
                    return;
                }

                var answered = result.Json.ContainsKey("players") ? result.Json["players"] as System.Collections.IEnumerable : null;
                foreach (var item in answered ?? new object[0])
                {
                    var player = item as Dictionary<string, object>;
                    ulong steam;
                    if (player == null || !ulong.TryParse(Field(player, "steamId"), NumberStyles.None, CultureInfo.InvariantCulture, out steam))
                    {
                        continue;
                    }

                    // L9-02 #3: a player not yet in this node's presence
                    // report is asked about again on a later tick.
                    var answeredStatus = Field(player, "status");
                    if (answeredStatus != "registered" && answeredStatus != "existing")
                    {
                        bool first;
                        lock (_watchGate)
                        {
                            first = !_notPresent.ContainsKey(steam);
                            _notPresent[steam] = Interlocked.Read(ref _updates) + NotPresentRetryTicks;
                        }

                        if (first)
                        {
                            Write("player-registered", "steam", Field(player, "steamId"), "status", answeredStatus);
                        }

                        continue;
                    }

                    lock (_watchGate)
                    {
                        _notPresent.Remove(steam);
                    }

                    lock (_watchGate)
                    {
                        _registered.Add(steam);
                    }

                    var owner = Field(player, "owner");
                    var redirect = player.ContainsKey("redirect") ? player["redirect"] as Dictionary<string, object> : null;
                    Write(
                        "player-registered",
                        "steam", Field(player, "steamId"),
                        "status", Field(player, "status"),
                        "key", Field(player, "logicalGrid"),
                        "owner", owner,
                        "kind", Field(player, "kind"),
                        "home", owner == _credential.Node ? "here" : "elsewhere",
                        "redirect", redirect == null ? string.Empty : Field(redirect, "action"));
                    var action = redirect == null ? string.Empty : Field(redirect, "action");
                    if (action == "home" || action == "lobby" || action == "stay")
                    {
                        // Older characters of theirs on this server are kept,
                        // never deleted: the operator is alerted instead.
                        int older;
                        lock (_watchGate)
                        {
                            HashSet<long> atJoin;
                            older = _joinCharacters.TryGetValue(steam, out atJoin) ? atJoin.Count : 0;
                        }

                        if (older > 0)
                        {
                            var kept = _watchClient.Post("/v1/lobby/strays/kept", new Dictionary<string, object>
                            {
                                { "schema", "heimdall.stray-kept.v1" },
                                { "steamId", Field(player, "steamId") },
                                { "home", owner },
                                { "count", older }
                            });
                            Write("stray-characters-kept", "steam", Field(player, "steamId"), "home", owner,
                                  "count", Number(older), "status", Number(kept.Status));
                        }

                        lock (_watchGate)
                        {
                            _strays.Enqueue(new Stray
                            {
                                Steam = steam,
                                Home = owner,
                                Action = action,
                                Reason = Field(redirect, "reason"),
                                Address = Field(redirect, "address"),
                                Notice = Field(redirect, "notice")
                            });
                        }
                    }
                }
            }
            catch (Exception error)
            {
                Write("player-register-failed", "count", Number(pending.Count), "reason", Describe(error));
            }
            finally
            {
                lock (_watchGate)
                {
                    _registerBusy = false;
                }

                FlushReport();
            }
        }

        // --------------------------------------------------------------
        // L1-17: send a player who joined the wrong server home
        // --------------------------------------------------------------

        /// <summary>How long a redirected player may stay before their fresh character is removed anyway (ticks, about 10 s).</summary>
        private const int StrayGraceTicks = 600;

        private sealed class Stray
        {
            public ulong Steam;
            public string Home;
            public string Action;
            public string Reason;
            public string Address;
            public string Notice;
            public long Due;
        }

        /// <summary>Characters each player had here when first seen this session (guarded by <see cref="_watchGate"/>).</summary>
        private readonly Dictionary<ulong, HashSet<long>> _joinCharacters = new Dictionary<ulong, HashSet<long>>();
        private readonly Queue<Stray> _strays = new Queue<Stray>();
        private readonly Dictionary<ulong, Stray> _strayCleanup = new Dictionary<ulong, Stray>();

        /// <summary>
        /// Game thread, on the watch tick. New decisions: tell the player and,
        /// for home or the lobby, send the client-mod move. Redirected players:
        /// once they are gone (or after <see cref="StrayGraceTicks"/>), close
        /// every character of theirs that wasn't here when they joined, so the
        /// wrong server never keeps (or saves again) a second character.
        /// </summary>
        private void HandleStrays()
        {
            var fresh = new List<Stray>();
            lock (_watchGate)
            {
                while (_strays.Count > 0)
                {
                    fresh.Add(_strays.Dequeue());
                }
            }

            foreach (var stray in fresh)
            {
                var identity = OnlineIdentity(stray.Steam);
                if (identity != 0 && !string.IsNullOrEmpty(stray.Notice))
                {
                    Sandbox.Game.MyVisualScriptLogicProvider.SendChatMessage(stray.Notice, "Heimdall", identity, "Blue");
                }

                var sent = false;
                if ((stray.Action == "home" || stray.Action == "lobby") && identity != 0 &&
                    MyAPIGateway.Multiplayer != null && HeimdallClient.HeimdallMoveMessage.ValidAddress(stray.Address))
                {
                    var bytes = HeimdallClient.HeimdallMoveMessage.Encode(stray.Address, 0);
                    sent = MyAPIGateway.Multiplayer.SendMessageTo(HeimdallClient.HeimdallMoveMessage.Channel, bytes, stray.Steam, true);
                }

                Write("home-redirect",
                      "steam", stray.Steam.ToString(CultureInfo.InvariantCulture),
                      "home", stray.Home ?? string.Empty,
                      "action", stray.Action,
                      "reason", stray.Reason ?? string.Empty,
                      "address", stray.Address ?? string.Empty,
                      "online", identity != 0 ? "true" : "false",
                      "sent", sent ? "true" : "false");
                if (stray.Action != "stay")
                {
                    stray.Due = _updates + StrayGraceTicks;
                    lock (_watchGate)
                    {
                        _strayCleanup[stray.Steam] = stray;
                    }
                }
            }

            List<Stray> due;
            lock (_watchGate)
            {
                due = new List<Stray>(_strayCleanup.Values);
            }

            // Lab only (no client): HEIMDALL_LAB_STRAY_ONLINE=1 treats the lab
            // stand-in as still connected, so the grace-end disconnect runs.
            var labOnline = LabSwitch.On("HEIMDALL_LAB_STRAY_ONLINE");
            foreach (var stray in due)
            {
                var identity = OnlineIdentity(stray.Steam);
                var gone = identity == 0 && !labOnline;
                if (!gone && _updates < stray.Due)
                {
                    continue;
                }

                HashSet<long> atJoin;
                lock (_watchGate)
                {
                    _strayCleanup.Remove(stray.Steam);
                    if (!_joinCharacters.TryGetValue(stray.Steam, out atJoin))
                    {
                        atJoin = new HashSet<long>();
                    }
                }

                var removed = new List<long>();
                var kept = 0;
                foreach (var entityId in CharactersOf(stray.Steam))
                {
                    if (atJoin.Contains(entityId))
                    {
                        kept++;
                        continue;
                    }

                    IMyEntity entity;
                    if (MyAPIGateway.Entities.TryGetEntityById(entityId, out entity) && entity != null && !entity.MarkedForClose)
                    {
                        entity.Close();
                        removed.Add(entityId);
                    }
                }

                Write("stray-characters-removed",
                      "steam", stray.Steam.ToString(CultureInfo.InvariantCulture),
                      "home", stray.Home ?? string.Empty,
                      "when", gone ? "left" : "grace-over",
                      "removed", Number(removed.Count),
                      "entities", string.Join(",", removed.ConvertAll<string>(Number).ToArray()),
                      "keptFromBefore", Number(kept));

                if (!gone)
                {
                    DisconnectStray(stray, identity);
                }

                FlushReport();
            }
        }

        /// <summary>
        /// L9-02 #1, game thread: the grace is over and the player is still
        /// connected, so their client ignored the move (no client mod, or a
        /// modified one). Tell them why, disconnect them (not a ban: they may
        /// rejoin at once), and forget their Steam ID so a rejoin is decided
        /// again. Audited here and at the Controller.
        /// </summary>
        private void DisconnectStray(Stray stray, long identity)
        {
            var reason = "Your character is on " + (stray.Home ?? "your home server") + ". Install the Heimdall client mod" +
                         (string.IsNullOrEmpty(stray.Address) ? "." : " or join " + stray.Address + ".");
            var kicked = "not-connected";
            if (identity != 0)
            {
                try
                {
                    Sandbox.Game.MyVisualScriptLogicProvider.SendChatMessage(reason, "Heimdall", identity, "Red");
                    var multiplayer = Sandbox.Engine.Multiplayer.MyMultiplayer.Static;
                    if (multiplayer != null)
                    {
                        multiplayer.KickClient(stray.Steam, true, false);
                        kicked = "kicked";
                    }
                    else
                    {
                        kicked = "no-multiplayer";
                    }
                }
                catch (Exception error)
                {
                    kicked = "error: " + Describe(error);
                }
            }

            lock (_watchGate)
            {
                _registered.Remove(stray.Steam);
            }

            Write("stray-disconnected",
                  "steam", stray.Steam.ToString(CultureInfo.InvariantCulture),
                  "home", stray.Home ?? string.Empty,
                  "address", stray.Address ?? string.Empty,
                  "reason", reason,
                  "result", kicked,
                  "forgotten", "true");
            var steamText = stray.Steam.ToString(CultureInfo.InvariantCulture);
            var home = stray.Home ?? string.Empty;
            _worker.Post(() =>
            {
                var audit = _watchClient.Post("/v1/lobby/strays/disconnected", new Dictionary<string, object>
                {
                    { "schema", "heimdall.stray-disconnected.v1" },
                    { "steamId", steamText },
                    { "home", home }
                });
                Write("stray-disconnected-audit", "steam", steamText, "status", Number(audit.Status));
                FlushReport();
            });
        }

        /// <summary>Game thread: the identity of an online player, or 0.</summary>
        private static long OnlineIdentity(ulong steam)
        {
            var players = new List<IMyPlayer>();
            MyAPIGateway.Players.GetPlayers(players, p => p != null && p.SteamUserId == steam && !p.IsBot);
            return players.Count == 0 ? 0 : players[0].IdentityId;
        }

        /// <summary>Game thread: every live character whose player is <paramref name="steam"/>.</summary>
        private HashSet<long> CharactersOf(ulong steam)
        {
            var found = new HashSet<long>();
            var entities = new HashSet<IMyEntity>();
            MyAPIGateway.Entities.GetEntities(entities, e => e is MyCharacter);
            foreach (var entity in entities)
            {
                var character = (MyCharacter)entity;
                if (character.Closed || character.MarkedForClose)
                {
                    continue;
                }

                var identity = character.GetPlayerIdentityId();
                if (identity == 0)
                {
                    identity = IdentityOf(character, character.GetObjectBuilder(false) as MyObjectBuilder_Character);
                }

                if (identity != 0 && MyAPIGateway.Players.TryGetSteamId(identity) == steam)
                {
                    found.Add(character.EntityId);
                }
            }

            return found;
        }

        private static string Field(Dictionary<string, object> map, string name)
        {
            object value;
            return map.TryGetValue(name, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
        }

        private const double GateTriggerMetres = 10.0;
        private int _lastSampleCount = -1;
        private long _gatesScannedAt;
        private List<KeyValuePair<string, VRageMath.Vector3D>> _gateBlocks = new List<KeyValuePair<string, VRageMath.Vector3D>>();

        /// <summary>Game thread: every terminal block named "[gate:&lt;id&gt;]" and its position.</summary>
        private void ScanGates()
        {
            _gatesScannedAt = Math.Max(1, _updates);
            var found = new List<KeyValuePair<string, VRageMath.Vector3D>>();
            var grids = new HashSet<IMyEntity>();
            MyAPIGateway.Entities.GetEntities(grids, e => e is IMyCubeGrid);
            foreach (var entity in grids)
            {
                var blocks = new List<IMySlimBlock>();
                ((IMyCubeGrid)entity).GetBlocks(blocks, b => b.FatBlock is Sandbox.ModAPI.IMyTerminalBlock);
                foreach (var block in blocks)
                {
                    var id = GateId(((Sandbox.ModAPI.IMyTerminalBlock)block.FatBlock).CustomName);
                    if (id != null && found.Count < 64)
                    {
                        found.Add(new KeyValuePair<string, VRageMath.Vector3D>(id, block.FatBlock.GetPosition()));
                    }
                }
            }

            if (found.Count != _gateBlocks.Count)
            {
                Write("watch-gates", "count", Number(found.Count), "gates", string.Join(",", found.ConvertAll(g => g.Key).ToArray()));
            }

            _gateBlocks = found;
        }

        /// <summary>"[gate:ring]" in a block name gives "ring"; the id follows the Controller's gate ids.</summary>
        internal static string GateId(string name)
        {
            if (string.IsNullOrEmpty(name))
            {
                return null;
            }

            var start = name.IndexOf("[gate:", StringComparison.OrdinalIgnoreCase);
            var end = start < 0 ? -1 : name.IndexOf(']', start);
            if (start < 0 || end < 0)
            {
                return null;
            }

            var id = name.Substring(start + 6, end - start - 6).Trim();
            return id.Length >= 1 && id.Length <= 64 ? id : null;
        }

        /// <summary>Worker thread: ask each gate where it leads, then request the transfer.</summary>
        private void GateRequests(List<KeyValuePair<long, KeyValuePair<string, VRageMath.Vector3D>>> nearGates,
                                  List<KeyValuePair<long, KeyValuePair<ulong, VRageMath.Vector3D>>> samples)
        {
            if (nearGates.Count == 0)
            {
                return;
            }

            var steamOf = new Dictionary<string, ulong>();
            foreach (var sample in samples)
            {
                steamOf[Number(sample.Key)] = sample.Value.Key;
            }

            foreach (var near in nearGates)
            {
                lock (_watchGate)
                {
                    if (_watchInFlight.Contains(near.Key))
                    {
                        continue;
                    }
                }

                var gate = near.Value.Key;
                var where = _watchClient.Get("/v1/gates/" + Uri.EscapeDataString(gate));
                if (where.Outcome != BridgeOutcome.Accepted || where.Json == null)
                {
                    Write("watch-gate", "entity", Number(near.Key), "gate", gate, "result", "gate-refused", "status", Number(where.Status), "error", where.Field("error"));
                    continue;
                }

                var p = near.Value.Value;
                var crossing = new Dictionary<string, object>
                {
                    { "entity", Number(near.Key) },
                    { "point", new object[] { p.X, p.Y, p.Z } },
                    { "owner", where.Field("owner") },
                    { "fromSector", where.Field("fromSector") },
                    { "toSector", where.Field("toSector") },
                    { "destination", where.Json.ContainsKey("destination") ? where.Json["destination"] : null }
                };
                Request(crossing, steamOf, "gate", gate);
            }
        }

        /// <summary>
        /// Worker thread: post the samples; for each crossing to a bound
        /// destination record the boundary intent, then write an ordinary
        /// transfer request (subject character, the player's key) that the
        /// worker picks up like any other. One transfer per entity at a time.
        /// </summary>
        private void ObserveAndRequest(List<KeyValuePair<long, KeyValuePair<ulong, VRageMath.Vector3D>>> samples)
        {
            try
            {
                var list = new List<object>();
                var steamOf = new Dictionary<string, ulong>();
                foreach (var sample in samples)
                {
                    var p = sample.Value.Value;
                    list.Add(new Dictionary<string, object>
                    {
                        { "entity", Number(sample.Key) },
                        { "point", new object[] { p.X, p.Y, p.Z } }
                    });
                    steamOf[Number(sample.Key)] = sample.Value.Key;
                }

                var result = _watchClient.Post("/v1/travel/observe", new Dictionary<string, object>
                {
                    { "schema", "heimdall.travel-observe.v1" },
                    { "margin", 25.0 },
                    { "samples", list.ToArray() }
                });
                if (result.Outcome != BridgeOutcome.Accepted || result.Json == null)
                {
                    Write("watch-observe-failed", "status", Number(result.Status), "error", result.Field("error"));
                    return;
                }

                var crossings = result.Json.ContainsKey("crossings") ? result.Json["crossings"] as System.Collections.IEnumerable : null;
                if (crossings == null)
                {
                    return;
                }

                foreach (var item in crossings)
                {
                    var crossing = item as Dictionary<string, object>;
                    if (crossing == null)
                    {
                        continue;
                    }

                    Request(crossing, steamOf, "boundary", null);
                }
            }
            catch (Exception error)
            {
                Write("watch-error", "reason", Describe(error));
            }
            finally
            {
                lock (_watchGate)
                {
                    _watchBusy = false;
                }
            }
        }

        private void Request(Dictionary<string, object> crossing, Dictionary<string, ulong> steamOf, string trigger, string gate)
        {
            var eventName = gate == null ? "watch-crossing" : "watch-gate";
            var entityText = Convert.ToString(crossing["entity"], CultureInfo.InvariantCulture);
            long entity;
            ulong steam;
            var destination = crossing.ContainsKey("destination") ? crossing["destination"] as Dictionary<string, object> : null;
            if (!long.TryParse(entityText, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out entity) ||
                !steamOf.TryGetValue(entityText, out steam))
            {
                return;
            }

            if (destination == null)
            {
                Write(eventName, "entity", entityText, "owner", Convert.ToString(crossing["owner"], CultureInfo.InvariantCulture), "result", "destination-not-enrolled");
                return;
            }

            lock (_watchGate)
            {
                if (!_watchInFlight.Add(entity))
                {
                    return;
                }
            }

            var logical = PlayerKey(steam);
            var row = _watchClient.Get("/v1/authority/" + logical);
            if (row.Outcome != BridgeOutcome.Accepted || row.Field("owner_node") != _credential.Node || row.Field("kind") != "player")
            {
                // The player's row must exist, be a player row and be ours.
                // L1-16 registers joining players on the watch tick; a crossing
                // seen before that answer arrives is simply seen again.
                Write(eventName, "entity", entityText, "result", "row-unusable", "status", Number(row.Status),
                      "owner", row.Field("owner_node"), "kind", row.Field("kind"));
                lock (_watchGate)
                {
                    _watchInFlight.Remove(entity);
                }

                return;
            }

            var sequence = Number(DateTime.UtcNow.Ticks / TimeSpan.TicksPerMillisecond);
            var attempt = TransferWire.RequestId(trigger + "-attempt", _credential.Session, entityText, sequence);
            var attemptKey = ActivationGrant.AttemptSchema + ":" + _credential.Cluster + ":" + _credential.Node + ":" + sequence + ":" + attempt;
            var point = crossing["point"];
            var intentBody = new Dictionary<string, object>
            {
                { "schema", "heimdall.transfer-intent.v1" },
                { "logicalGrid", logical },
                { "attemptKey", attemptKey },
                { "trigger", trigger },
                { "point", point },
                { "radius", 5.0 }
            };
            if (gate != null)
            {
                intentBody["gate"] = gate;
            }

            var intent = _watchClient.Post("/v1/transfers/intent", intentBody);
            if (intent.Outcome != BridgeOutcome.Accepted)
            {
                Write(eventName, "entity", entityText, "result", "intent-refused", "status", Number(intent.Status), "error", intent.Field("error"));
                lock (_watchGate)
                {
                    _watchInFlight.Remove(entity);
                }

                return;
            }

            var request = new Dictionary<string, object>
            {
                { "schema", SourceWorker.RequestSchema },
                { "subject", TransferPayload.SubjectCharacter },
                { "logicalGrid", logical },
                { "grid", entityText },
                { "origin", _credential.Node },
                { "sequence", sequence },
                { "attempt", attempt },
                { "expectedEpoch", row.Field("owner_epoch") },
                { "destination", destination }
            };
            var inbox = Path.Combine(_channel, "requests");
            Directory.CreateDirectory(inbox);
            StagingFiles.PublishExclusive(Path.Combine(inbox, trigger + "-" + entityText + "-" + sequence + ".json"), new System.Web.Script.Serialization.JavaScriptSerializer().Serialize(request));
            Write(eventName, "entity", entityText, "result", "requested", "trigger", trigger, "gate", gate ?? string.Empty, "attemptKey", attemptKey, "logicalGrid", logical,
                  "fromSector", Convert.ToString(crossing["fromSector"], CultureInfo.InvariantCulture),
                  "toSector", Convert.ToString(crossing["toSector"], CultureInfo.InvariantCulture),
                  "destination", Convert.ToString(destination["node"], CultureInfo.InvariantCulture));
        }

        /// <summary>The Controller's player key: the first 128 bits of SHA-256("heimdall-player\n" + steam), hex.</summary>
        internal static string PlayerKey(ulong steam)
        {
            using (var sha = System.Security.Cryptography.SHA256.Create())
            {
                var hash = sha.ComputeHash(new UTF8Encoding(false).GetBytes("heimdall-player\n" + steam.ToString(CultureInfo.InvariantCulture)));
                var hex = new StringBuilder(32);
                for (var i = 0; i < 16; i++)
                {
                    hex.Append(hash[i].ToString("x2", CultureInfo.InvariantCulture));
                }

                return hex.ToString();
            }
        }

        // --------------------------------------------------------------
        // F2: parked characters (--player-transfer; off by default)
        // --------------------------------------------------------------

        private readonly Dictionary<string, string> _characterDigests = new Dictionary<string, string>(StringComparer.Ordinal);

        /// <summary>
        /// Game thread: the character as a one-member "group", only while it is
        /// parked: alive, not closing, and controlled by nobody (its player is
        /// offline). Null otherwise; the worker then keeps waiting.
        /// </summary>
        /// <summary>The character's player identity: the builder's owning identity, else the engine's.</summary>
        internal static long IdentityOf(MyCharacter character, MyObjectBuilder_Character builder)
        {
            var owning = builder == null ? 0 : builder.OwningPlayerIdentityId ?? 0;
            return owning != 0 ? owning : character.GetPlayerIdentityId();
        }

        private static MyCharacter Parked(long id, out string reason)
        {
            IMyEntity entity;
            var character = MyAPIGateway.Entities.TryGetEntityById(id, out entity) ? entity as MyCharacter : null;
            if (character == null || entity.Closed || entity.MarkedForClose)
            {
                reason = "character-missing";
                return null;
            }

            if (character.IsDead)
            {
                reason = "character-dead";
                return null;
            }

            if (MyAPIGateway.Players.GetPlayerControllingEntity(entity) != null)
            {
                reason = "character-controlled";
                return null;
            }

            reason = string.Empty;
            return character;
        }

        /// <summary>
        /// Game thread. The parked character's builder, with its inventory,
        /// and its player's world-independent key. Serialization runs on the
        /// worker. The structure digest is the character fingerprint.
        /// </summary>
        private void SnapshotCharacter(SourceExportRequest request)
        {
            var watch = Stopwatch.StartNew();
            string reason;
            var character = Parked(request.LocalEntity, out reason);
            if (character == null)
            {
                _worker.CompleteExport(new SourceExport { Key = request.Key, Detail = reason });
                return;
            }

            if (request.Members == null || request.Members.Length != 1 || request.Members[0] != request.LocalEntity)
            {
                _worker.CompleteExport(new SourceExport { Key = request.Key, Detail = "group-changed:character" });
                return;
            }

            var builder = character.GetObjectBuilder(false) as MyObjectBuilder_Character;
            var identity = IdentityOf(character, builder);
            var steam = identity == 0 ? 0UL : MyAPIGateway.Players.TryGetSteamId(identity);
            if (builder == null || steam == 0)
            {
                _worker.CompleteExport(new SourceExport { Key = request.Key, Detail = builder == null ? "no-character-builder" : "character-no-player" });
                return;
            }

            var ownerKey = "steam:" + steam.ToString(CultureInfo.InvariantCulture);
            var owners = new Dictionary<long, string> { { identity, ownerKey } };
            var fingerprint = CharacterReader.Fingerprint(builder, ownerKey);
            var known = MySession.Static.Players.TryGetIdentity(identity);
            var name = known != null ? known.DisplayName : character.DisplayName;
            lock (_saveGate)
            {
                _characterDigests[request.Key] = fingerprint.Digest;
            }

            var snapshotMs = watch.Elapsed.TotalMilliseconds;
            var channel = _channel;
            var key = request.Key;
            _worker.Post(() => SerializeCharacter(key, builder, owners, fingerprint, name ?? string.Empty, channel, snapshotMs, identity));
        }

        /// <summary>Worker thread: one protobuf MyObjectBuilder_Character in the payload container.</summary>
        private void SerializeCharacter(string key, MyObjectBuilder_Character builder, Dictionary<long, string> owners, CharacterFingerprint.Result fingerprint, string name, string channel, double snapshotMs, long identity)
        {
            var watch = Stopwatch.StartNew();
            var staging = Path.Combine(channel, "source", key, "character.part.pb");
            Directory.CreateDirectory(Path.GetDirectoryName(staging));
            ulong bytes;
            if (!MyObjectBuilderSerializer.SerializePB(staging, false, builder, out bytes))
            {
                _worker.CompleteExport(new SourceExport { Key = key, Detail = "serialize-failed" });
                return;
            }

            var payload = TransferPayload.Wrap(File.ReadAllBytes(staging), owners, TransferPayload.SubjectCharacter);
            File.Delete(staging);
            _worker.CompleteExport(new SourceExport
            {
                Key = key,
                Payload = payload,
                StructureSha256 = fingerprint.Digest,
                StructureScheme = CharacterFingerprint.Scheme,
                Blocks = 1,
                GridNames = new[] { name },
                Detail = "subject=character;identity=" + Number(identity) +
                         ";items=" + fingerprint.Lines.ToString(CultureInfo.InvariantCulture) +
                         ";totalRaw=" + fingerprint.TotalRaw.ToString(CultureInfo.InvariantCulture) +
                         ";snapshotMs=" + snapshotMs.ToString("0.###", CultureInfo.InvariantCulture) +
                         ";serializeMs=" + watch.Elapsed.TotalMilliseconds.ToString("0.###", CultureInfo.InvariantCulture)
            });
        }

        /// <summary>
        /// Game thread, before a character's removal: the live inventory must
        /// still be what was exported. There is no character write gate yet
        /// (L1-08, known gap), so a change is reported loudly; the copy still
        /// leaves, because the destination's durable copy is the one owner.
        /// </summary>
        private void CheckCharacterBeforeRemoval(SourceExportRequest removal)
        {
            string exported;
            lock (_saveGate)
            {
                _characterDigests.TryGetValue(removal.Key, out exported);
            }

            IMyEntity entity;
            var character = MyAPIGateway.Entities.TryGetEntityById(removal.LocalEntity, out entity) ? entity as MyCharacter : null;
            if (character == null)
            {
                Write("source-character-check", "key", removal.Key, "result", "missing");
                return;
            }

            var liveBuilder = character.GetObjectBuilder(false) as MyObjectBuilder_Character;
            var identity = IdentityOf(character, liveBuilder);
            var steam = identity == 0 ? 0UL : MyAPIGateway.Players.TryGetSteamId(identity);
            var live = CharacterReader.Fingerprint(liveBuilder, "steam:" + steam.ToString(CultureInfo.InvariantCulture));
            var controlled = MyAPIGateway.Players.GetPlayerControllingEntity(entity) != null;
            Write(
                "source-character-check",
                "key", removal.Key,
                "result", exported == null ? "no-export-digest" : (live.Digest == exported && !controlled ? "unchanged" : "CHANGED"),
                "exported", exported ?? string.Empty,
                "live", live.Digest,
                "controlled", controlled ? "true" : "false");
        }

        /// <summary>Game thread: the destination saved; the fenced source copy leaves the world.</summary>
        private void Remove(SourceExportRequest removal)
        {
            if (removal.Subject == TransferPayload.SubjectCharacter)
            {
                CheckCharacterBeforeRemoval(removal);
            }

            // Every member leaves; tops before the root so no link is left dangling.
            var members = removal.Members ?? new[] { removal.LocalEntity };

            // F3: seated passengers leave with the ship. Closing a grid ejects
            // its pilots into the world (L1-09 live run: a second copy of the
            // passenger stayed on the source), so every seated character is
            // closed first, in its seat.
            var closedPassengers = new List<string>();
            foreach (var member in members)
            {
                IMyEntity entity;
                var grid = MyAPIGateway.Entities.TryGetEntityById(member, out entity) ? entity as IMyCubeGrid : null;
                if (grid == null)
                {
                    continue;
                }

                var seats = new List<IMySlimBlock>();
                grid.GetBlocks(seats, b => b.FatBlock is Sandbox.Game.Entities.MyCockpit);
                foreach (var seat in seats)
                {
                    var pilot = ((Sandbox.Game.Entities.MyCockpit)seat.FatBlock).Pilot;
                    if (pilot != null && !pilot.Closed)
                    {
                        closedPassengers.Add(Number(pilot.EntityId));
                        pilot.Close();
                    }
                }
            }

            if (closedPassengers.Count > 0)
            {
                Write("source-passengers-closed", "key", removal.Key, "ids", string.Join(",", closedPassengers.ToArray()));
            }
            for (var index = members.Length - 1; index >= 0; index--)
            {
                IMyEntity entity;
                if (MyAPIGateway.Entities.TryGetEntityById(members[index], out entity) && entity != null && !entity.Closed)
                {
                    entity.Close();
                }
            }

            // L1-13: the grids now live on the destination (it saved them), so a
            // player's restore here of an archive holding them would duplicate the
            // ship. Every member id goes to L2's backup slot. Best effort: never
            // blocks or fails the transfer.
            if (removal.Subject != TransferPayload.SubjectCharacter)
            {
                string departedError;
                var departed = DepartedNotice.Notify(
                    delegate { return AppDomain.CurrentDomain.GetData(DepartedNotice.Slot); },
                    members,
                    removal.ToNode,
                    out departedError);
                Write(
                    "source-departed",
                    "key", removal.Key,
                    "outcome", departed,
                    "to", removal.ToNode ?? string.Empty,
                    "grids", DepartedNotice.Ids(members).Length.ToString(CultureInfo.InvariantCulture),
                    "error", departedError);
            }

            lock (_saveGate)
            {
                _removedAwaitingSave[removal.Key] = removal.LocalEntity;
                _saveStarted.Remove(removal.Key);
            }

            _worker.ReportRemoved(removal.Key);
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

        /// <summary>A save begins: it covers a removal only if the grid is already gone.</summary>
        private void OnSavingCheckpoint(MyObjectBuilder_Checkpoint checkpoint)
        {
            lock (_saveGate)
            {
                foreach (var pair in _removedAwaitingSave)
                {
                    IMyEntity entity;
                    var present = MyAPIGateway.Entities.TryGetEntityById(pair.Value, out entity) && entity != null &&
                                  !entity.Closed && !entity.MarkedForClose;
                    if (!present)
                    {
                        _saveStarted.Add(pair.Key);
                        _saveBeganUtc = DateTime.UtcNow;
                        _saveWorld = MySession.Static != null ? MySession.Static.CurrentPath : null;
                    }
                }
            }
        }

        private void OnSaved(bool success, string path)
        {
            var covered = new List<string>();
            string world;
            DateTime began;
            lock (_saveGate)
            {
                if (!success)
                {
                    return;
                }

                foreach (var key in _saveStarted)
                {
                    covered.Add(key);
                    _removedAwaitingSave.Remove(key);
                }

                _saveStarted.Clear();
                world = _saveWorld;
                began = _saveBeganUtc;
            }

            foreach (var key in covered)
            {
                // OnSaved fires at the snapshot; the worker waits for the disk.
                _worker.ReportSaved(key, world, began);
                Write("source-saved", "key", key, "success", "true", "world", world ?? string.Empty, "engineSaving", SaveEvidence.EngineSaving() ? "true" : "false");
            }
        }

        // --------------------------------------------------------------
        // Report: queued on any thread, written by the worker.
        // --------------------------------------------------------------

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
            for (var i = 0; i + 1 < pairs.Length; i += 2)
            {
                line.Append(",\"").Append(Escape(pairs[i])).Append("\":\"").Append(Escape(pairs[i + 1] ?? string.Empty)).Append('"');
            }

            line.Append("}\r\n");
            lock (_reportGate)
            {
                if (_reportLines.Count < MaxQueuedReportLines)
                {
                    _reportLines.Enqueue(line.ToString());
                }
            }
        }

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
                File.AppendAllText(_report, text.ToString(), new UTF8Encoding(false));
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

        private static string Number(long value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }

        private static string Describe(Exception error)
        {
            return error.GetType().Name + ": " + error.Message;
        }
    }
}

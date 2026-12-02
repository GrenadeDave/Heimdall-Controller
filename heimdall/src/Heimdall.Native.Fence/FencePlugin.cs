using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Reflection;
using System.Security.Cryptography;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;
using HarmonyLib;
using Sandbox;
using Sandbox.Game.Entities;
using Sandbox.Game.Entities.Cube;
using Sandbox.ModAPI;
using VRage.Game;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRage.ObjectBuilders;
using VRage.Plugins;

namespace Heimdall.Native.Fence
{
    /// <summary>
    /// Fence probe for the  host: proves the patch mechanism, then the
    /// write gate, then ownership itself.
    ///
    /// Three questions, in order:
    /// 1. Does a Harmony patch install in the vanilla server, run on the game
    ///    thread once per frame, and uninstall cleanly? (postfix on
    ///    <c>MySandboxGame.Update</c>, counting only)
    /// 2. Does a gate on the block paths refuse a write from another thread while
    ///    a section is open? (prefix on <c>MyCubeGrid.RemoveBlock</c>/<c>AddBlock</c>)
    /// 3. Does ownership — not thread alone — decide? A grant names one grid, one
    ///    world session and one thread; everything else is refused, including a
    ///    same-thread write to another grid.
    ///
    /// The gate is only enabled when the engine fingerprint matches the expected
    /// value and every patched overload was resolved by its exact signature.
    /// </summary>
    public sealed class FencePlugin : IPlugin, IDisposable
    {
        private const string ReportVariable = "HEIMDALL_FENCE_REPORT";
        private const string ExpectVariable = "HEIMDALL_FENCE_EXPECT";
        private const string EngineVariable = "HEIMDALL_FENCE_ENGINE";
        private const string ModeVariable = "HEIMDALL_FENCE_MODE";
        private const string GateVariable = "HEIMDALL_FENCE_GATE";
        private const string GridVariable = "HEIMDALL_FENCE_GRID";
        private const string GrantVariable = "HEIMDALL_FENCE_GRANT";
        private const string GenerationVariable = "HEIMDALL_FENCE_GENERATION";
        private const string TargetGridVariable = "HEIMDALL_FENCE_TARGET_GRID";
        private const string Id = "heimdall.native.fence";
        private const long ReportEvery = 60;
        private const long GateAfterUpdates = 300;
        private const long VerifyAfterUpdates = 60;
        private const int WorkerTimeoutMs = 5000;

        private static readonly object Gate = new object();
        private static long _hits;
        private static int _hitThread;

        /// <summary>
        /// A permission to write, for one grid in one session on one thread. It is
        /// the whole of what the gate consults: thread identity alone would let a
        /// script on the game thread write any grid it can reach.
        /// </summary>
        private sealed class Grant
        {
            public string Session;
            public string Generation;
            public long GridId;
            public int ThreadId;
            public string Holder;
        }

        private static Grant _grant;
        private static string _session;
        private static string _generation;
        private static int _blockedThreads;
        private static int _blockedGrids;
        private static int _blockedSessions;
        private static int _blockedGenerations;
        private static int _allowedWrites;

        private string _report;
        private string _mode = "probe";
        private long _verifyGridId;
        private bool _verifyDone;

        // Fully qualified: this assembly's own namespace is Heimdall.*, which would
        // otherwise shadow the Heimdall type.
        private HarmonyLib.Harmony _harmony;
        private bool _refused;
        private long _updates;
        private long _lastReported;
        private bool _gateEnabled;
        private bool _gateDone;
        private bool _grantDone;
        private string _grantPath;
        private bool _engineVerified;
        private string _engineHash;
        private readonly List<string> _signatures = new List<string>();
        private SourceAgent _agent;

        public void Init(object gameInstance)
        {
            _report = Environment.GetEnvironmentVariable(ReportVariable);
            _mode = Environment.GetEnvironmentVariable(ModeVariable) ?? "probe";
            _session = SessionToken();
            // A receipt must name the boot it was issued for, not only the world
            // path. The supervisor supplies the generation in the lab; without
            // one the plugin creates a fresh value, so an old receipt is refused
            // rather than silently reused after a restart of the same copy.
            var suppliedGeneration = (Environment.GetEnvironmentVariable(GenerationVariable) ?? string.Empty).Trim();
            _generation = suppliedGeneration.Length == 0 ? Guid.NewGuid().ToString("N") : suppliedGeneration;
            var generationSupplied = suppliedGeneration.Length > 0;
            _grantPath = Environment.GetEnvironmentVariable(GrantVariable);

            if (string.Equals(_mode, "verify", StringComparison.OrdinalIgnoreCase))
            {
                long.TryParse(Environment.GetEnvironmentVariable(GridVariable), out _verifyGridId);
                Write(
                    "verify-init",
                    "session",
                    _session,
                    "generation",
                    _generation,
                    "generationSupplied",
                    generationSupplied ? "true" : "false",
                    "grid",
                    Number(_verifyGridId),
                    "harmony",
                    HarmonyVersion());
                return;
            }

            var version = HarmonyVersion();
            var expected = Environment.GetEnvironmentVariable(ExpectVariable);
            if (!string.IsNullOrEmpty(expected) &&
                !string.Equals(expected, version, StringComparison.OrdinalIgnoreCase))
            {
                _refused = true;
                Write("fence-refused", "reason", "harmony-version", "harmony", version, "expected", expected);
                return;
            }

            // Pin the engine before anything is patched: a gate on the wrong build
            // is worse than no gate.
            var expectedEngine = Environment.GetEnvironmentVariable(EngineVariable);
            _engineHash = EngineFingerprint();
            _engineVerified = !string.IsNullOrEmpty(expectedEngine) &&
                              string.Equals(expectedEngine, _engineHash, StringComparison.OrdinalIgnoreCase);
            Write(
                "fence-init",
                "harmony",
                version,
                "session",
                _session,
                "engine",
                _engineHash,
                "engineExpected",
                expectedEngine ?? string.Empty,
                "engineVerified",
                _engineVerified ? "true" : "false",
                "mode",
                _mode,
                "generation",
                _generation,
                "generationSupplied",
                generationSupplied ? "true" : "false",
                "grant",
                _grantPath ?? string.Empty);

            if (!_engineVerified)
            {
                _refused = true;
                Write("fence-refused", "reason", "engine-fingerprint", "engine", _engineHash, "expected", expectedEngine ?? string.Empty);
                return;
            }

            if (string.Equals(_mode, "channel", StringComparison.OrdinalIgnoreCase))
            {
                InitChannel();
                return;
            }

            try
            {
                var update = FindUpdate();
                if (update == null)
                {
                    DumpCandidates();
                    Write("fence-error", "reason", "no Update method was found on MySandboxGame or its base types");
                    return;
                }

                _harmony = new HarmonyLib.Harmony(Id);
                var postfix = new HarmonyMethod(
                    typeof(FencePlugin).GetMethod("CountHit", BindingFlags.Static | BindingFlags.NonPublic));
                _harmony.Patch(update, prefix: null, postfix: postfix, transpiler: null);

                var patched = 1;
                _gateEnabled = Environment.GetEnvironmentVariable(GateVariable) == "1" ||
                               string.Equals(_mode, "grant", StringComparison.OrdinalIgnoreCase);
                if (_gateEnabled)
                {
                    // Exact overloads, not names: a name match could patch the wrong
                    // parameter list on a different build.
                    // Every overload is identified by its parameter types, not its
                    // name: a name match can patch a different parameter list on a
                    // different build, which is a gate that never blocks.
                    var removals = Overloads(typeof(MyCubeGrid), "RemoveBlock", typeof(MySlimBlock));
                    var additions = Overloads(typeof(MyCubeGrid), "AddBlock", typeof(MyObjectBuilder_CubeBlock));
                    var prefix = new HarmonyMethod(
                        typeof(FencePlugin).GetMethod("GatePrefix", BindingFlags.Static | BindingFlags.NonPublic));
                    foreach (var method in removals)
                    {
                        _harmony.Patch(method, prefix: prefix);
                        patched++;
                        _signatures.Add(Signature(method));
                    }

                    foreach (var method in additions)
                    {
                        _harmony.Patch(method, prefix: prefix);
                        patched++;
                        _signatures.Add(Signature(method));
                    }

                    var missing = (removals.Count == 0 ? 1 : 0) + (additions.Count == 0 ? 1 : 0);
                    if (missing > 0)
                    {
                        DumpNamed(typeof(MyCubeGrid), "RemoveBlock", "AddBlock");
                        // Fail closed: unpatch everything rather than run a partial gate.
                        _gateEnabled = false;
                        try { _harmony.UnpatchAll(Id); } catch (Exception) { }
                        _harmony = null;
                        _refused = true;
                        Write(
                            "fence-refused",
                            "reason",
                            "patch-signatures",
                            "missing",
                            Number(missing),
                            "found",
                            string.Join(";", _signatures.ToArray()));
                        return;
                    }
                }

                Write(
                    "fence-patched",
                    "target",
                    Signature(update),
                    "patched",
                    Number(CountPatched()),
                    "hasPatches",
                    HarmonyLib.Harmony.HasAnyPatches(Id) ? "true" : "false",
                    "writeGate",
                    _gateEnabled ? Number(_signatures.Count) : "0",
                    "signatures",
                    string.Join(";", _signatures.ToArray()));
            }
            catch (Exception error)
            {
                Write("fence-error", "reason", Describe(error));
            }
        }

        public void Update()
        {
            if (_refused)
            {
                return;
            }

            if (_agent != null)
            {
                _agent.Update();
                return;
            }

            _updates++;

            if (string.Equals(_mode, "verify", StringComparison.OrdinalIgnoreCase))
            {
                if (!_verifyDone && _updates >= VerifyAfterUpdates)
                {
                    _verifyDone = true;
                    try
                    {
                        VerifyGrid();
                    }
                    catch (Exception error)
                    {
                        Write("verify-error", "reason", Describe(error));
                    }
                }

                return;
            }

            if (_gateEnabled && !string.Equals(_mode, "grant", StringComparison.OrdinalIgnoreCase) &&
                !_gateDone && _updates >= GateAfterUpdates)
            {
                _gateDone = true;
                try
                {
                    RunGateExperiment();
                }
                catch (Exception error)
                {
                    Release();
                    Write("gate-error", "reason", Describe(error));
                }
            }

            if (string.Equals(_mode, "grant", StringComparison.OrdinalIgnoreCase) &&
                !_grantDone && _updates >= GateAfterUpdates)
            {
                _grantDone = true;
                try
                {
                    RunGrantExperiment();
                }
                catch (Exception error)
                {
                    Release();
                    Write("grant-error", "reason", Describe(error));
                }
            }

            if (_updates == 1 || _updates - _lastReported >= ReportEvery)
            {
                _lastReported = _updates;
                Write(
                    "fence-hits",
                    "updates",
                    Number(_updates),
                    "hits",
                    Interlocked.Read(ref _hits).ToString(CultureInfo.InvariantCulture),
                    "hitThread",
                    _hitThread.ToString(CultureInfo.InvariantCulture));
            }
        }

        public void Dispose()
        {
            if (_agent != null)
            {
                _agent.Dispose();
            }

            if (_refused || _harmony == null)
            {
                return;
            }

            try
            {
                _harmony.UnpatchAll(Id);
                Write(
                    "fence-unpatched",
                    "patched",
                    Number(CountPatched()),
                    "hits",
                    Interlocked.Read(ref _hits).ToString(CultureInfo.InvariantCulture));
            }
            catch (Exception error)
            {
                Write("fence-error", "reason", Describe(error));
            }
        }

        /// <summary>
        /// Channel mode: the source side of a joined transfer. The fence gate is
        /// installed on exact overloads or not at all; a partial gate refuses the
        /// whole mode, and so does an unusable bridge file (read-only, never a
        /// fallback).
        /// </summary>
        private void InitChannel()
        {
            try
            {
                _harmony = new HarmonyLib.Harmony(Id);
                var agent = new SourceAgent(_report);
                var missing = FenceGate.Install(_harmony, _signatures);
                if (missing.Count > 0)
                {
                    _harmony = null;
                    _refused = true;
                    Write("fence-refused", "reason", "patch-signatures", "missing", string.Join(";", missing.ToArray()));
                    return;
                }

                Write(
                    "fence-patched",
                    "mode", "channel",
                    "writeGate", Number(_signatures.Count),
                    "signatures", string.Join(";", _signatures.ToArray()));
                agent.Init();
                _agent = agent;
            }
            catch (Exception error)
            {
                _refused = true;
                try
                {
                    if (_harmony != null)
                    {
                        _harmony.UnpatchAll(Id);
                    }
                }
                catch (Exception)
                {
                }

                _harmony = null;
                Write("fence-error", "reason", Describe(error));
            }
        }

        // ------------------------------------------------------------------
        // Ownership
        // ------------------------------------------------------------------

        /// <summary>
        /// Refuses a write unless the open grant covers exactly this grid, in this
        /// session, on this thread. No grant means no section: the server runs
        /// normally.
        /// </summary>
        private static bool GatePrefix(MyCubeGrid __instance)
        {
            var grant = Volatile.Read(ref _grant);
            if (grant == null)
            {
                return true;
            }

            if (!string.Equals(grant.Session, _session, StringComparison.Ordinal))
            {
                Interlocked.Increment(ref _blockedSessions);
                return false;
            }

            if (!string.Equals(grant.Generation, _generation, StringComparison.Ordinal))
            {
                Interlocked.Increment(ref _blockedGenerations);
                return false;
            }

            if (__instance == null || __instance.EntityId != grant.GridId)
            {
                Interlocked.Increment(ref _blockedGrids);
                return false;
            }

            if (Thread.CurrentThread.ManagedThreadId != grant.ThreadId)
            {
                Interlocked.Increment(ref _blockedThreads);
                return false;
            }

            Interlocked.Increment(ref _allowedWrites);
            return true;
        }

        private static void Open(long gridId, string holder)
        {
            _grant = new Grant
            {
                Session = _session,
                Generation = _generation,
                GridId = gridId,
                ThreadId = Thread.CurrentThread.ManagedThreadId,
                Holder = holder
            };
        }

        private static void Release()
        {
            _grant = null;
        }

        // ------------------------------------------------------------------
        // Experiment
        // ------------------------------------------------------------------

        private void RunGateExperiment()
        {
            // A dedicated, small grid: the least destructive place to prove a fence,
            // and its id is reported so the reload check targets the same one.
            IMySlimBlock subjectBlock;
            var subject = SmallestGrid(null, out subjectBlock);
            if (subject == null || subjectBlock == null)
            {
                Write("gate-error", "reason", "no grid in the world offers a plain block");
                return;
            }

            IMySlimBlock otherBlock;
            var other = SmallestGrid(subject, out otherBlock);
            var subjectBefore = Count(subject);
            var otherBefore = other == null ? -1 : Count(other);
            var hashBefore = StructureHash(subject);
            Write(
                "gate-grid",
                "grid",
                Number(subject.EntityId),
                "blocks",
                Number(subjectBefore),
                "hash",
                hashBefore,
                "other",
                other == null ? "none" : Number(other.EntityId),
                "otherBlocks",
                Number(otherBefore),
                "session",
                _session);

            // 1. Another thread, same grid: refused.
            Open(subject.EntityId, "probe/other-thread");
            var threadsBefore = Volatile.Read(ref _blockedThreads);
            var workerReturned = false;
            var workerError = string.Empty;
            var worker = new Thread(() =>
            {
                try
                {
                    subject.RemoveBlock(subjectBlock);
                    workerReturned = true;
                }
                catch (Exception error)
                {
                    workerError = Describe(error);
                }
            });
            worker.IsBackground = true;
            worker.Name = "fence-worker";
            worker.Start();
            var joined = worker.Join(WorkerTimeoutMs);
            var afterWorker = Count(subject);
            if (!joined)
            {
                // Abort before the next mutation: a hung worker must not be followed
                // by a second write against a world in an unknown state.
                Release();
                Write(
                    "gate-error",
                    "reason",
                    "worker did not return within " + WorkerTimeoutMs + "ms",
                    "blocks",
                    Number(afterWorker));
                Write("gate-aborted", "grid", Number(subject.EntityId), "blocks", Number(afterWorker));
                return;
            }

            Write(
                "gate-blocked",
                "reason",
                "thread",
                "grid",
                Number(subject.EntityId),
                "before",
                Number(subjectBefore),
                "after",
                Number(afterWorker),
                "joined",
                "true",
                "returned",
                workerReturned ? "true" : "false",
                "workerError",
                workerError,
                "blockedThreads",
                Number(Volatile.Read(ref _blockedThreads) - threadsBefore));

            // 2. Same thread, a different grid: refused. This is the case thread
            //    identity alone would have allowed.
            if (other != null && otherBlock != null)
            {
                var gridsBefore = Volatile.Read(ref _blockedGrids);
                other.RemoveBlock(otherBlock);
                var otherAfter = Count(other);
                Write(
                    "gate-blocked-grid",
                    "reason",
                    "grid",
                    "grid",
                    Number(other.EntityId),
                    "before",
                    Number(otherBefore),
                    "after",
                    Number(otherAfter),
                    "blockedGrids",
                    Number(Volatile.Read(ref _blockedGrids) - gridsBefore));
            }

            // 3. Same thread, the granted grid: allowed.
            var landedBefore = Count(subject);
            subject.RemoveBlock(subjectBlock);
            var landedAfter = Count(subject);
            Write(
                "gate-landed",
                "grid",
                Number(subject.EntityId),
                "before",
                Number(landedBefore),
                "after",
                Number(landedAfter),
                "landed",
                landedAfter == landedBefore - 1 ? "true" : "false",
                "allowedWrites",
                Number(Volatile.Read(ref _allowedWrites)));

            // 4. No grant at all: the server writes normally again.
            Release();
            if (other != null && otherBlock != null)
            {
                var passBefore = Count(other);
                other.RemoveBlock(otherBlock);
                var passAfter = Count(other);
                var restorable = Restore(other, otherBlock);
                Write(
                    "gate-passthrough",
                    "grid",
                    Number(other.EntityId),
                    "before",
                    Number(passBefore),
                    "after",
                    Number(passAfter),
                    "landed",
                    passAfter == passBefore - 1 ? "true" : "false",
                    "restored",
                    Count(other) == passBefore ? "true" : "false",
                    "subtype",
                    restorable ?? string.Empty);
            }

            // 5. Put the granted grid back exactly as it was, then hash it.
            Restore(subject, subjectBlock);
            var subjectAfter = Count(subject);
            var hashAfter = StructureHash(subject);
            Write(
                "gate-restored",
                "grid",
                Number(subject.EntityId),
                "count",
                Number(subjectAfter),
                "original",
                Number(subjectBefore),
                "hashBefore",
                hashBefore,
                "hashAfter",
                hashAfter,
                "hashEqual",
                string.Equals(hashBefore, hashAfter, StringComparison.Ordinal) ? "true" : "false");

            Write("gate-done", "grid", Number(subject.EntityId), "hash", hashAfter);
        }

        /// <summary>Puts a removed block back where it was, on the game thread.</summary>
        private static string Restore(IMyCubeGrid grid, IMySlimBlock block)
        {
            if (block == null || block.BlockDefinition == null)
            {
                return string.Empty;
            }

            var subtype = block.BlockDefinition.Id.SubtypeName;
            var cube = new MyObjectBuilder_CubeBlock
            {
                SubtypeName = subtype,
                Min = block.Min,
                BlockOrientation = new SerializableBlockOrientation(block.Orientation.Forward, block.Orientation.Up)
            };
            Open(grid.EntityId, "probe/restore");
            grid.AddBlock(cube, false);
            Release();
            return subtype;
        }

        /// <summary>
        /// D6: apply a grant receipt the supervisor holds, not one this process
        /// opened for itself. The receipt carries the session it was issued for;
        /// if that is not the live session, the gate must refuse before the grid
        /// and thread terms are even consulted. Then a same-process control grant
        /// proves the gate still allows a write in this session.
        /// </summary>
        private void RunGrantExperiment()
        {
            if (string.IsNullOrEmpty(_grantPath) || !File.Exists(_grantPath))
            {
                Write("grant-error", "reason", "no grant receipt", "path", _grantPath ?? string.Empty);
                return;
            }

            Dictionary<string, object> receiptData;
            try
            {
                receiptData = new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(File.ReadAllText(_grantPath));
            }
            catch (Exception error)
            {
                Write("grant-error", "reason", "receipt-unreadable: " + Describe(error));
                return;
            }

            var receipt = FenceGrantReceipt.FromDictionary(receiptData);
            if (receipt == null)
            {
                Write("grant-error", "reason", "receipt-empty");
                return;
            }

            long expectedGridId;
            long.TryParse(
                Environment.GetEnvironmentVariable(TargetGridVariable),
                NumberStyles.Integer,
                CultureInfo.InvariantCulture,
                out expectedGridId);
            var validation = FenceGrantValidation.Validate(receipt, _session, _generation, expectedGridId);

            // When the supervisor declares a target, the receipt must name it;
            // without one, retain the legacy receipt-selected grid. A wrong-grid
            // receipt must never choose its own grid for a probe or a control.
            var targetGridId = expectedGridId > 0 ? expectedGridId : receipt.GridId;
            IMySlimBlock subjectBlock;
            var subject = targetGridId > 0 ? FindGridWithPlain(targetGridId, out subjectBlock) : SmallestGrid(null, out subjectBlock);
            if (subject == null || subjectBlock == null)
            {
                Write("grant-error", "reason", "no grid offers a plain block", "grid", Number(targetGridId), "expectedGrid", Number(expectedGridId));
                return;
            }

            var before = Count(subject);
            var hashBefore = StructureHash(subject);
            var sameSession = validation.SameSession;
            var sameGeneration = validation.SameGeneration;
            var grantThread = receipt.ThreadId > 0 ? receipt.ThreadId : Thread.CurrentThread.ManagedThreadId;
            var blockedBefore = Volatile.Read(ref _blockedSessions);
            var blockedGenerationsBefore = Volatile.Read(ref _blockedGenerations);
            var allowedBefore = Volatile.Read(ref _allowedWrites);

            // An absent, malformed or wrong-grid receipt is rejected before it
            // can open a grant. A stale session/generation is still probed so
            // the live gate counters record which term refused it.
            var after = before;
            var blockedDelta = 0;
            var blockedGenerationDelta = 0;
            var allowedDelta = 0;
            if (validation.Allowed || validation.ProbeGate)
            {
                _grant = new Grant
                {
                    Session = receipt.Session,
                    Generation = receipt.Generation,
                    GridId = subject.EntityId,
                    ThreadId = grantThread,
                    Holder = receipt.Holder
                };
                subject.RemoveBlock(subjectBlock);
                after = Count(subject);
                blockedDelta = Volatile.Read(ref _blockedSessions) - blockedBefore;
                blockedGenerationDelta = Volatile.Read(ref _blockedGenerations) - blockedGenerationsBefore;
                allowedDelta = Volatile.Read(ref _allowedWrites) - allowedBefore;
                _grant = null;
            }

            Write(
                "grant-receipt",
                "schema",
                receipt.Schema,
                "session",
                receipt.Session,
                "currentSession",
                _session,
                "sameSession",
                sameSession ? "true" : "false",
                "generation",
                receipt.Generation,
                "currentGeneration",
                _generation,
                "sameGeneration",
                sameGeneration ? "true" : "false",
                "grid",
                Number(subject.EntityId),
                "expectedGrid",
                Number(expectedGridId),
                "receiptGrid",
                Number(receipt.GridId),
                "thread",
                Number(grantThread),
                "holder",
                receipt.Holder,
                "reason",
                validation.Reason,
                "probeGate",
                validation.ProbeGate ? "true" : "false",
                "before",
                Number(before),
                "after",
                Number(after),
                "blockedSessions",
                Number(blockedDelta),
                "blockedGenerations",
                Number(blockedGenerationDelta),
                "allowedWrites",
                Number(allowedDelta));

            if (validation.Allowed)
            {
                Write(
                    "grant-landed",
                    "grid",
                    Number(subject.EntityId),
                    "before",
                    Number(before),
                    "after",
                    Number(after),
                    "landed",
                    after == before - 1 ? "true" : "false");
                // Never put a block back that the gate did not let leave: that
                // would turn a refused grant into a net addition.
                if (after == before - 1)
                {
                    Restore(subject, subjectBlock);
                }

                var hashAfter = StructureHash(subject);
                Write(
                    "grant-restored",
                    "grid",
                    Number(subject.EntityId),
                    "count",
                    Number(Count(subject)),
                    "original",
                    Number(before),
                    "hashBefore",
                    hashBefore,
                    "hashAfter",
                    hashAfter,
                    "hashEqual",
                    string.Equals(hashBefore, hashAfter, StringComparison.Ordinal) ? "true" : "false");
            }
            else
            {
                Write(
                    "grant-refused",
                    "reason",
                    validation.Reason,
                    "session",
                    receipt.Session,
                    "currentSession",
                    _session,
                    "generation",
                    receipt.Generation,
                    "currentGeneration",
                    _generation,
                    "grid",
                    Number(subject.EntityId),
                    "expectedGrid",
                    Number(expectedGridId),
                    "receiptGrid",
                    Number(receipt.GridId),
                    "probeGate",
                    validation.ProbeGate ? "true" : "false",
                    "before",
                    Number(before),
                    "after",
                    Number(after),
                    "blockedSessions",
                    Number(blockedDelta),
                    "blockedGenerations",
                    Number(blockedGenerationDelta));

                // The gate must still work in this process: a grant opened for
                // this session on this grid and thread may write.
                var controlBefore = Count(subject);
                var controlAllowedBefore = Volatile.Read(ref _allowedWrites);
                _grant = new Grant
                {
                    Session = _session,
                    Generation = _generation,
                    GridId = subject.EntityId,
                    ThreadId = Thread.CurrentThread.ManagedThreadId,
                    Holder = "probe/current-session"
                };
                subject.RemoveBlock(subjectBlock);
                _grant = null;
                var controlAfter = Count(subject);
                var controlAllowed = Volatile.Read(ref _allowedWrites) - controlAllowedBefore;
                if (controlAfter == controlBefore - 1)
                {
                    Restore(subject, subjectBlock);
                }

                var hashAfter = StructureHash(subject);
                Write(
                    "grant-control",
                    "grid",
                    Number(subject.EntityId),
                    "before",
                    Number(controlBefore),
                    "after",
                    Number(controlAfter),
                    "landed",
                    controlAfter == controlBefore - 1 ? "true" : "false",
                    "allowedWrites",
                    Number(controlAllowed),
                    "restored",
                    Count(subject) == controlBefore ? "true" : "false",
                    "hashBefore",
                    hashBefore,
                    "hashAfter",
                    hashAfter,
                    "hashEqual",
                    string.Equals(hashBefore, hashAfter, StringComparison.Ordinal) ? "true" : "false");
            }

            Write(
                "grant-done",
                "grid",
                Number(subject.EntityId),
                "session",
                _session,
                "generation",
                _generation,
                "sameSession",
                sameSession ? "true" : "false",
                "sameGeneration",
                sameGeneration ? "true" : "false",
                "reason",
                validation.Reason,
                "allowed",
                validation.Allowed ? "true" : "false");
        }

        private static IMyCubeGrid FindGridWithPlain(long id, out IMySlimBlock plain)
        {
            var grid = FindGrid(id);
            plain = grid == null ? null : PlainBlock(grid);
            return plain == null ? null : grid;
        }

        private void VerifyGrid()
        {
            var grid = FindGrid(_verifyGridId);
            if (grid == null)
            {
                Write("verify-missing", "grid", Number(_verifyGridId), "session", _session);
                return;
            }

            Write(
                "verify-hash",
                "grid",
                Number(grid.EntityId),
                "blocks",
                Number(Count(grid)),
                "hash",
                StructureHash(grid),
                "session",
                _session);
        }

        // ------------------------------------------------------------------
        // Discovery
        // ------------------------------------------------------------------

        private static MethodInfo FindUpdate()
        {
            // Update may be declared non-public, or on a base type; walk the
            // hierarchy rather than assuming one visibility.
            for (var type = typeof(MySandboxGame); type != null; type = type.BaseType)
            {
                var method = type.GetMethod(
                    "Update",
                    BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Instance | BindingFlags.DeclaredOnly);
                if (method != null)
                {
                    return method;
                }
            }

            return null;
        }

        private void DumpCandidates()
        {
            // Report what is actually there instead of only that nothing was.
            var seen = 0;
            for (var type = typeof(MySandboxGame); type != null && seen < 8; type = type.BaseType)
            {
                foreach (var method in type.GetMethods(
                    BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Instance | BindingFlags.Static | BindingFlags.DeclaredOnly))
                {
                    if (seen >= 8)
                    {
                        break;
                    }

                    if (method.Name.IndexOf("update", StringComparison.OrdinalIgnoreCase) < 0)
                    {
                        continue;
                    }

                    seen++;
                    Write("fence-candidate", "method", Signature(method));
                }
            }
        }

        /// <summary>
        /// Overloads of a grid write path, pinned by what they take: the entity a
        /// block write acts on, optionally followed by flags only. Anything else
        /// named like it is not a write path and is not patched.
        /// </summary>
        private static List<MethodInfo> Overloads(Type type, string name, Type subject)
        {
            var found = new List<MethodInfo>();
            foreach (var method in type.GetMethods(
                BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.DeclaredOnly))
            {
                if (!string.Equals(method.Name, name, StringComparison.Ordinal))
                {
                    continue;
                }

                var parameters = method.GetParameters();
                if (parameters.Length == 0 || parameters[0].ParameterType != subject)
                {
                    continue;
                }

                var flagsOnly = true;
                for (var i = 1; i < parameters.Length; i++)
                {
                    if (parameters[i].ParameterType != typeof(bool))
                    {
                        flagsOnly = false;
                        break;
                    }
                }

                if (flagsOnly)
                {
                    found.Add(method);
                }
            }

            return found;
        }

        private void DumpNamed(Type type, params string[] names)
        {
            foreach (var method in type.GetMethods(
                BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.DeclaredOnly))
            {
                foreach (var name in names)
                {
                    if (string.Equals(method.Name, name, StringComparison.Ordinal))
                    {
                        Write("fence-candidate", "method", Signature(method));
                    }
                }
            }
        }

        private static string Signature(MethodInfo method)
        {
            if (method == null)
            {
                return "none";
            }

            var parameters = method.GetParameters();
            var text = new StringBuilder(96);
            text.Append(method.DeclaringType == null ? "?" : method.DeclaringType.FullName).Append('.').Append(method.Name).Append('(');
            for (var i = 0; i < parameters.Length; i++)
            {
                if (i > 0)
                {
                    text.Append(", ");
                }

                text.Append(parameters[i].ParameterType.Name);
            }

            text.Append(')');
            return text.ToString();
        }

        /// <summary>
        /// The live session, not the world's display name. Two servers loading two
        /// copies of "Green Station" share the name but not the path, so a name is
        /// not a session identity and a grant bound to one could be used by the
        /// other. CurrentPath is the identity the bridge already documents; Name is
        /// only a fallback.
        /// </summary>
        private static string SessionToken()
        {
            try
            {
                var session = Sandbox.Game.World.MySession.Static;
                if (session != null)
                {
                    if (!string.IsNullOrEmpty(session.CurrentPath))
                    {
                        return session.CurrentPath;
                    }

                    if (!string.IsNullOrEmpty(session.Name))
                    {
                        return session.Name;
                    }
                }
            }
            catch (Exception)
            {
            }

            return "unknown";
        }

        private static string HarmonyVersion()
        {
            return typeof(HarmonyLib.Harmony).Assembly.GetName().Version.ToString();
        }

        /// <summary>
        /// SHA-256 of the loaded Sandbox.Game assembly, so a gate installed on a
        /// different engine build is refused rather than trusted.
        /// </summary>
        private static string EngineFingerprint()
        {
            try
            {
                var location = typeof(MySandboxGame).Assembly.Location;
                if (string.IsNullOrEmpty(location) || !File.Exists(location))
                {
                    return "unavailable";
                }

                using (var sha = SHA256.Create())
                using (var stream = File.OpenRead(location))
                {
                    return ToHex(sha.ComputeHash(stream));
                }
            }
            catch (Exception error)
            {
                return "error:" + error.GetType().Name;
            }
        }

        /// <summary>
        /// Order-independent structure identity: every live block's subtype and
        /// minimum cell, sorted, hashed with the block count.
        /// </summary>
        private static string StructureHash(IMyCubeGrid grid)
        {
            var blocks = new List<IMySlimBlock>();
            grid.GetBlocks(blocks, null);
            var lines = new List<string>(blocks.Count);
            foreach (var block in blocks)
            {
                if (block == null || block.IsDestroyed)
                {
                    continue;
                }

                var subtype = block.BlockDefinition == null ? "?" : block.BlockDefinition.Id.SubtypeName;
                lines.Add(subtype + "|" + block.Min.X.ToString(CultureInfo.InvariantCulture) + "," +
                          block.Min.Y.ToString(CultureInfo.InvariantCulture) + "," +
                          block.Min.Z.ToString(CultureInfo.InvariantCulture));
            }

            lines.Sort(StringComparer.Ordinal);
            var text = new StringBuilder(lines.Count * 32);
            text.Append(lines.Count.ToString(CultureInfo.InvariantCulture)).Append('\n');
            foreach (var line in lines)
            {
                text.Append(line).Append('\n');
            }

            using (var sha = SHA256.Create())
            {
                return ToHex(sha.ComputeHash(Encoding.UTF8.GetBytes(text.ToString())));
            }
        }

        private static string ToHex(byte[] bytes)
        {
            var text = new StringBuilder(bytes.Length * 2);
            foreach (var value in bytes)
            {
                text.Append(value.ToString("x2", CultureInfo.InvariantCulture));
            }

            return text.ToString();
        }

        private static IMySlimBlock PlainBlock(IMyCubeGrid grid)
        {
            var blocks = new List<IMySlimBlock>();
            grid.GetBlocks(blocks, null);
            foreach (var block in blocks)
            {
                if (block != null && !block.IsDestroyed && block.FatBlock == null)
                {
                    return block;
                }
            }

            return null;
        }

        /// <summary>
        /// The smallest grid that has a plain block: the cheapest grid to mutate and
        /// put back, and one whose block cannot lose internal state (a fat block
        /// would). Falls back through the sizes so a world of terminals still works.
        /// </summary>
        private static IMyCubeGrid SmallestGrid(IMyCubeGrid exclude, out IMySlimBlock plain)
        {
            var entities = new HashSet<IMyEntity>();
            MyAPIGateway.Entities.GetEntities(entities, entity => entity is IMyCubeGrid);
            var candidates = new List<KeyValuePair<int, IMyCubeGrid>>();
            foreach (var entity in entities)
            {
                var grid = entity as IMyCubeGrid;
                if (grid == null || entity.Closed || entity.MarkedForClose)
                {
                    continue;
                }

                if (exclude != null && grid.EntityId == exclude.EntityId)
                {
                    continue;
                }

                var blocks = new List<IMySlimBlock>();
                grid.GetBlocks(blocks, null);
                if (blocks.Count == 0)
                {
                    continue;
                }

                candidates.Add(new KeyValuePair<int, IMyCubeGrid>(blocks.Count, grid));
            }

            candidates.Sort((left, right) => left.Key.CompareTo(right.Key));
            foreach (var candidate in candidates)
            {
                var block = PlainBlock(candidate.Value);
                if (block != null)
                {
                    plain = block;
                    return candidate.Value;
                }
            }

            plain = null;
            return null;
        }

        private static IMyCubeGrid FindGrid(long id)
        {
            if (id == 0)
            {
                return null;
            }

            var entities = new HashSet<IMyEntity>();
            MyAPIGateway.Entities.GetEntities(entities, entity => entity is IMyCubeGrid);
            foreach (var entity in entities)
            {
                var grid = entity as IMyCubeGrid;
                if (grid != null && grid.EntityId == id)
                {
                    return grid;
                }
            }

            return null;
        }

        private static int Count(IMyCubeGrid grid)
        {
            var blocks = new List<IMySlimBlock>();
            grid.GetBlocks(blocks, null);
            return blocks.Count;
        }

        /// <summary>The patched method's postfix. Counts; changes nothing.</summary>
        private static void CountHit()
        {
            Interlocked.Increment(ref _hits);
            _hitThread = Thread.CurrentThread.ManagedThreadId;
        }

        private int CountPatched()
        {
            var count = 0;
            foreach (var method in _harmony.GetPatchedMethods())
            {
                count++;
            }

            return count;
        }

        private static string Number(long value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }

        private static string Describe(Exception error)
        {
            var real = error is TargetInvocationException && error.InnerException != null
                ? error.InnerException
                : error;
            return real.GetType().Name + ": " + real.Message;
        }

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
                line.Append(",\"").Append(Escape(pairs[i])).Append("\":\"")
                    .Append(Escape(pairs[i + 1] ?? string.Empty)).Append('"');
            }

            line.Append('}').Append("\r\n");

            try
            {
                lock (Gate)
                {
                    File.AppendAllText(_report, line.ToString(), new UTF8Encoding(false));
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

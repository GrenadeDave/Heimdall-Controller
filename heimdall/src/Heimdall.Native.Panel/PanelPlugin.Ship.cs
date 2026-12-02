using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using Heimdall.Sdk;
using HeimdallClient;
using Sandbox.Game.Entities;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using VRage.Game;
using VRage.Game.Entity;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRage.ObjectBuilders;
using VRageMath;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// L7-02: Fix ship (<c>grids.fix</c> → <c>ext.panel.fix</c>) and Convert
    /// respawn ship (<c>grids.keep</c> → <c>ext.panel.keep</c>). The player
    /// picks the grid from My grids; there is no aiming or seat mechanic.
    ///
    /// <para>Fix: re-check (ownership of every grid in the physical group,
    /// nobody seated, nobody standing on it, no enemy within 1 km, not in
    /// transfer, no L2 job on it) → L2's verified archive of exactly the live
    /// group (COMMANDS.md §10 archiver, reason <c>panel-fix</c>) → re-check →
    /// close the group → re-add it in place from its own builders (velocities
    /// zeroed, IDs remapped) → receipt with the archive ID and old→new IDs.
    /// No verified archive means no change.</para>
    ///
    /// <para>Keep: clear <c>IsRespawnGrid</c> on every respawn grid of the
    /// group (synced, saved in the grid's builder), with an optional durable
    /// "one per N hours" limit per player.</para>
    /// </summary>
    public sealed partial class PanelPlugin
    {
        private const string ArchiverSlot = "heimdall.commands.archiver.v1";
        private const string RefreshSlot = "heimdall.backup.v1.refresh";
        private const string RefreshApplySlot = "heimdall.refresh.apply.v1";
        /// <summary>L2, when published: record a fixed ship's new IDs as a copy of its backup (asked 30 Nov).</summary>
        private const string LineageSlot = "heimdall.backup.v1.lineage";
        private const string KeepHoursVariable = "HEIMDALL_PANEL_KEEP_LIMIT_HOURS";
        private const int MaxFixJobs = 2;
        private const long ArchiveWaitMs = 120000;
        private const int CloseWaitFrames = 300;
        private const int AddWaitFrames = 1800;
        /// <summary>L7-15: L4's isSettled needs 200 frames after a reveal; wait up to 15 s.</summary>
        private const int SettleWaitFrames = 900;
        /// <summary>Covers settling, the archive wait and the close; the lease ends anyway when the old grids close.</summary>
        private const int FixLeaseSeconds = 300;

        private readonly List<FixJob> _fixes = new List<FixJob>();
        private readonly object _archiveGate = new object();
        private readonly Queue<KeyValuePair<FixJob, IDictionary<string, object>>> _archived = new Queue<KeyValuePair<FixJob, IDictionary<string, object>>>();
        private int _keepHours;
        private bool _fixOn;
        private KeepLedger _ledger;

        private enum FixStage
        {
            /// <summary>L7-15: leased and revealed, waiting for L4's isSettled before any check.</summary>
            Settling,
            Archiving,
            Closing,
            Adding,
            Done
        }

        private sealed class FixJob
        {
            public CommandContext Context;
            public long Identity;
            public long RootId;
            public string Name;
            public List<long> Members;
            public FixStage Stage;
            public long StartedMs;
            public long ArchiveAskedMs;
            /// <summary>L4's concealment lease on the old group (0: none).</summary>
            public long Lease;
            public string ArchiveId;
            public List<MyCubeGrid> Closing;
            public List<MyObjectBuilder_CubeGrid> Builders;
            public bool[] Added;
            public int Frames;
            public string Refresh = "none";
        }

        private void RegisterShipCommands()
        {
            // L7-07b: the keep limit is set by RefreshSwitches (the Controller's panel settings, or the lab's HEIMDALL_PANEL_KEEP_LIMIT_HOURS).

            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "fix")
            {
                Usage = "!panel fix <gridId>",
                Summary = "Reload one of your stuck ships in place, after a verified backup.",
                CooldownSeconds = FixRules.CooldownSeconds
            }, FixShip));
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "keep")
            {
                Usage = "!panel keep <gridId>",
                Summary = "Keep your respawn ship: it will no longer be removed as a respawn ship.",
                CooldownSeconds = KeepRules.CooldownSeconds
            }, KeepShip));
            _report.Write("ship-commands", "fixEnabled", _fixOn, "fixCooldownSeconds", FixRules.CooldownSeconds, "keepCooldownSeconds", KeepRules.CooldownSeconds, "keepLimitHours", _keepHours);
        }

        private void ResetShipJobs()
        {
            // A new session: the grids of any old job are gone with the old world.
            foreach (var job in _fixes)
            {
                job.Context.Fail("The server reloaded the world before the fix finished.", "session-changed;archive=" + (job.ArchiveId ?? string.Empty));
                // The old world's leases are gone with it: just forget the token.
                job.Lease = 0;
            }

            _fixes.Clear();
            lock (_archiveGate)
            {
                _archived.Clear();
            }

            _ledger = null;
        }

        // ---- Fix ship -----------------------------------------------------

        /// <summary>
        /// L7-08: Fix ship is offered (fix=1 on the grids answer) only when the owner has it on and
        /// L2's Backup plugin is here to take the backup first; otherwise its button would always fail.
        /// </summary>
        private bool FixAvailable()
        {
            return _fixOn && AppDomain.CurrentDomain.GetData(ArchiverSlot) != null;
        }

        private void FixShip(CommandContext context)
        {
            RefreshSwitches(false);
            long identity;
            long entityId;
            if (!_fixOn)
            {
                // Chat and panel alike: the command stays registered so the refusal is clear and audited.
                context.Fail(FixRules.OffText, "fix-disabled");
                return;
            }

            if (!Identity(context, out identity))
            {
                return;
            }

            if (!PanelDefaults.TryEntityId(context.Arguments, out entityId))
            {
                context.Fail("Usage: !panel fix <gridId> (the number from !panel grids).", "bad-argument");
                return;
            }

            string refusal;
            var root = PanelGrids.Find(entityId, identity, out refusal);
            if (root == null)
            {
                context.Fail(refusal == "grid-gone" ? "That grid no longer exists." : "That grid is not yours.", refusal + ";grid=" + Id(entityId));
                return;
            }

            var grids = PanelGroup.Physical(root);
            var ids = PanelGroup.Ids(grids);
            foreach (var job in _fixes)
            {
                foreach (var id in ids)
                {
                    if (job.Members.Contains(id))
                    {
                        context.Fail("That ship is already being fixed.", "fix-running;grid=" + Id(entityId));
                        return;
                    }
                }
            }

            if (_fixes.Count >= MaxFixJobs)
            {
                context.Fail("The server is fixing other ships. Try again in a minute.", "fix-queue-full");
                return;
            }

            var fix = new FixJob
            {
                Context = context,
                Identity = identity,
                RootId = entityId,
                Name = root.DisplayName ?? string.Empty,
                Members = ids,
                Stage = FixStage.Settling,
                StartedMs = NowMs()
            };

            // L7-15 (CONCEALMENT.md 5.2): lease with reveal before reading seats, nearby players or
            // the transfer state, then wait for isSettled. No slot: concealment is off, fix as before.
            var conceal = ConcealSlot.Find();
            if (conceal != null && AppDomain.CurrentDomain.GetData(ArchiverSlot) == null)
            {
                // Nothing could be fixed: don't wake the ship for it.
                context.Fail("Backups are not running on this server, so ships cannot be fixed.", "no-archiver;grid=" + Id(entityId));
                return;
            }

            if (conceal != null)
            {
                fix.Lease =conceal.Lease(entityId, "fix ship " + context.RequestId, FixLeaseSeconds, true);
                if (fix.Lease == 0)
                {
                    _report.Write("fix-lease", "requestId", context.RequestId, "root", entityId, "token", 0L);
                    context.Fail("The ship could not be woken up, so nothing was changed. Try again in a minute.", "conceal-lease-failed;grid=" + Id(entityId));
                    return;
                }

                var settled = conceal.IsSettled(entityId);
                _report.Write("fix-lease", "requestId", context.RequestId, "root", entityId, "token", fix.Lease, "settled", settled);
                if (!settled)
                {
                    _fixes.Add(fix);
                    return;
                }
            }

            BeginFix(fix, root);
        }

        /// <summary>The checks and the archive request, once the group is awake (or was never concealed).</summary>
        private void BeginFix(FixJob fix, MyCubeGrid root)
        {
            var context = fix.Context;
            var grids = PanelGroup.Physical(root);
            fix.Members = PanelGroup.Ids(grids);
            var verdict = FixRules.Check(PanelGroup.Facts(grids, fix.Identity));
            if (!verdict.Allowed)
            {
                EndFixQuietly(fix);
                Refused(context, verdict, fix.RootId, "check");
                return;
            }

            var archiver = AppDomain.CurrentDomain.GetData(ArchiverSlot) as Action<IDictionary<string, object>, Action<IDictionary<string, object>>>;
            if (archiver == null)
            {
                EndFixQuietly(fix);
                context.Fail("Backups are not running on this server, so ships cannot be fixed.", "no-archiver;grid=" + Id(fix.RootId));
                return;
            }

            fix.Stage = FixStage.Archiving;
            fix.ArchiveAskedMs = NowMs();
            if (!_fixes.Contains(fix))
            {
                _fixes.Add(fix);
            }

            var request = new Dictionary<string, object>
            {
                { "schema", "heimdall.commands.archive-request.v1" },
                { "requestId", context.RequestId },
                { "actor", context.Actor },
                { "reason", "panel-fix" },
                { "linkType", "Physical" },
                { "rootEntityId", fix.RootId },
                { "gridEntityIds", fix.Members.ToArray() }
            };
            _report.Write("fix-archive-asked", "requestId", context.RequestId, "identity", fix.Identity, "root", fix.RootId, "grids", fix.Members.Count);
            try
            {
                // The archiver may answer on any thread: the tick picks the answer up.
                archiver(request, delegate(IDictionary<string, object> result)
                {
                    lock (_archiveGate)
                    {
                        _archived.Enqueue(new KeyValuePair<FixJob, IDictionary<string, object>>(fix, result));
                    }
                });
            }
            catch (Exception error)
            {
                EndFixQuietly(fix);
                _report.Write("step-error", "step", "archiver", "error", error.GetType().Name, "message", error.Message);
                context.Fail("The backup could not be started, so nothing was changed.", "archiver-error;grid=" + Id(fix.RootId));
            }
        }

        /// <summary>A refusal before the archive: the caller answers; the job ends and its lease is released.</summary>
        private void EndFixQuietly(FixJob fix)
        {
            fix.Stage = FixStage.Done;
            _fixes.Remove(fix);
            EndLease(fix);
        }

        private void EndLease(FixJob job)
        {
            if (job.Lease == 0)
            {
                return;
            }

            var conceal = ConcealSlot.Find();
            var released = conceal != null && conceal.Release(job.Lease);
            _report.Write("fix-lease-released", "requestId", job.Context.RequestId, "token", job.Lease, "released", released);
            job.Lease = 0;
        }

        private void ShipTick()
        {
            if (_fixes.Count == 0)
            {
                return;
            }

            while (true)
            {
                KeyValuePair<FixJob, IDictionary<string, object>> answer;
                lock (_archiveGate)
                {
                    if (_archived.Count == 0)
                    {
                        break;
                    }

                    answer = _archived.Dequeue();
                }

                if (_fixes.Contains(answer.Key) && answer.Key.Stage == FixStage.Archiving)
                {
                    Guarded(answer.Key, delegate { Archived(answer.Key, answer.Value); });
                }
            }

            foreach (var job in _fixes.ToArray())
            {
                var fix = job;
                Guarded(fix, delegate { Advance(fix); });
            }

            _fixes.RemoveAll(j => j.Stage == FixStage.Done);
        }

        private void Guarded(FixJob job, Action step)
        {
            try
            {
                step();
            }
            catch (Exception error)
            {
                _report.Write("step-error", "step", "fix-" + job.Stage.ToString().ToLowerInvariant(), "error", error.GetType().Name, "message", error.Message);
                Finish(job, false, job.Stage == FixStage.Settling || job.Stage == FixStage.Archiving || job.Stage == FixStage.Closing && job.Closing == null
                    ? "The fix failed, so nothing was changed."
                    : LostText(job), "fix-error;stage=" + job.Stage.ToString().ToLowerInvariant());
            }
        }

        private void Archived(FixJob job, IDictionary<string, object> result)
        {
            object value;
            var verified = result != null && result.TryGetValue("verified", out value) && value is bool && (bool)value;
            var archiveId = Text(result, "archiveId");
            var archived = result != null && result.TryGetValue("archivedEntityIds", out value) ? value as long[] : null;
            job.ArchiveId = archiveId;
            _report.Write("fix-archived", "requestId", job.Context.RequestId, "verified", verified, "archiveId", archiveId,
                "archived", archived == null ? 0 : archived.Length, "detail", Text(result, "detail"));

            // The live group again, now: anything may have moved while L2 worked.
            MyEntity entity;
            var root = MyEntities.TryGetEntityById(job.RootId, out entity) ? entity as MyCubeGrid : null;
            if (root == null || root.Closed || root.MarkedForClose)
            {
                Finish(job, false, "That grid no longer exists.", "grid-gone;archive=" + archiveId);
                return;
            }

            var grids = PanelGroup.Physical(root);
            var live = PanelGroup.Ids(grids);
            var verdict = FixRules.CheckArchive(verified, archiveId, archived, live);
            if (verdict.Allowed && !FixRules.SameSet(live, job.Members))
            {
                verdict = new Verdict("group-changed", "The ship changed while it was being backed up, so nothing was changed.");
            }

            if (verdict.Allowed)
            {
                verdict = FixRules.Check(PanelGroup.Facts(grids, job.Identity));
            }

            if (!verdict.Allowed)
            {
                Finish(job, false, verdict.Text, verdict.Code + ";archive=" + archiveId + ";stage=recheck");
                return;
            }

            // Take the builders, then close. Builders first: if anything throws, nothing is closed yet.
            var builders = new List<MyObjectBuilder_CubeGrid>();
            foreach (var grid in grids)
            {
                var builder = grid.GetObjectBuilder(true) as MyObjectBuilder_CubeGrid;
                if (builder == null)
                {
                    Finish(job, false, "The fix failed, so nothing was changed.", "no-builder;grid=" + Id(grid.EntityId) + ";archive=" + archiveId);
                    return;
                }

                builder.LinearVelocity = Vector3.Zero;
                builder.AngularVelocity = Vector3.Zero;
                builders.Add(builder);
            }

            job.Builders = builders;
            job.Closing = grids;
            job.Stage = FixStage.Closing;
            job.Frames = 0;
            foreach (var grid in grids)
            {
                grid.Close();
            }

            _report.Write("fix-closing", "requestId", job.Context.RequestId, "grids", grids.Count);
        }

        private void Advance(FixJob job)
        {
            switch (job.Stage)
            {
                case FixStage.Settling:
                    job.Frames++;
                    MyEntity found;
                    var root = MyEntities.TryGetEntityById(job.RootId, out found) ? found as MyCubeGrid : null;
                    if (root == null || root.Closed || root.MarkedForClose)
                    {
                        Finish(job, false, "That grid no longer exists.", "grid-gone;stage=settling");
                        return;
                    }

                    var conceal = ConcealSlot.Find();
                    if (conceal == null || conceal.IsSettled(job.RootId))
                    {
                        _report.Write("fix-settled", "requestId", job.Context.RequestId, "frames", job.Frames);
                        job.Frames = 0;
                        BeginFix(job, root);
                    }
                    else if (job.Frames > SettleWaitFrames)
                    {
                        Finish(job, false, "The ship did not wake up in time, so nothing was changed. Try again in a minute.", "settle-timeout;frames=" + N(job.Frames));
                    }

                    return;

                case FixStage.Archiving:
                    if (NowMs() - job.ArchiveAskedMs > ArchiveWaitMs)
                    {
                        Finish(job, false, "The backup took too long, so nothing was changed.", "archive-timeout");
                    }

                    return;

                case FixStage.Closing:
                    job.Frames++;
                    var open = 0;
                    foreach (var grid in job.Closing)
                    {
                        if (!grid.Closed)
                        {
                            open++;
                        }
                    }

                    if (open > 0)
                    {
                        if (job.Frames > CloseWaitFrames)
                        {
                            Finish(job, false, LostText(job), "close-timeout;open=" + N(open) + ";archive=" + job.ArchiveId);
                        }

                        return;
                    }

                    var entities = new List<MyObjectBuilder_EntityBase>();
                    foreach (var builder in job.Builders)
                    {
                        entities.Add(builder);
                    }

                    // Fresh IDs for the grids and their blocks: nothing may collide with what the engine still remembers.
                    MyAPIGateway.Entities.RemapObjectBuilderCollection(entities);
                    job.Refresh = Refresh(job.Builders);
                    job.Added = new bool[job.Builders.Count];
                    job.Stage = FixStage.Adding;
                    job.Frames = 0;
                    for (var i = 0; i < job.Builders.Count; i++)
                    {
                        var index = i;
                        var added = job.Added;
                        MyAPIGateway.Entities.CreateFromObjectBuilderParallel(job.Builders[i], true, delegate(IMyEntity done)
                        {
                            added[index] = done != null;
                        });
                    }

                    _report.Write("fix-adding", "requestId", job.Context.RequestId, "grids", job.Builders.Count, "closeFrames", job.Frames);
                    return;

                case FixStage.Adding:
                    job.Frames++;
                    var all = true;
                    foreach (var added in job.Added)
                    {
                        all &= added;
                    }

                    if (!all)
                    {
                        if (job.Frames > AddWaitFrames)
                        {
                            Finish(job, false, LostText(job), "add-timeout;archive=" + job.ArchiveId);
                        }

                        return;
                    }

                    Added(job);
                    return;
            }
        }

        private void Added(FixJob job)
        {
            var newIds = new List<long>();
            var missing = 0;
            foreach (var builder in job.Builders)
            {
                MyEntity entity;
                if (MyEntities.TryGetEntityById(builder.EntityId, out entity) && entity is MyCubeGrid && !entity.MarkedForClose)
                {
                    newIds.Add(builder.EntityId);
                }
                else
                {
                    missing++;
                }
            }

            var mapping = FixRules.Mapping(job.Members, newIds);
            var lineage = Lineage(job.ArchiveId, newIds);
            if (missing > 0)
            {
                Finish(job, false, LostText(job), "add-missing;missing=" + N(missing) + ";archive=" + job.ArchiveId + ";ids=" + mapping + ";lineage=" + lineage);
                return;
            }

            var text = FixRules.DoneText(job.Name, newIds.Count, job.ArchiveId);
            Keep(job.Context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpFix,
                Status = HeimdallPanelMessage.StatusOk,
                Text = text,
                Meta = "grid=" + Id(newIds[0]) + ";oldGrid=" + Id(job.RootId) + ";grids=" + N(newIds.Count) + ";archive=" + HeimdallPanelMessage.MetaValue(job.ArchiveId)
                    + ";addFrames=" + N(job.Frames) + ";refresh=" + HeimdallPanelMessage.MetaValue(job.Refresh) + ";lineage=" + lineage
            });
            Finish(job, true, text, "fixed;archive=" + job.ArchiveId + ";ids=" + mapping + ";refresh=" + job.Refresh + ";lineage=" + lineage);
        }

        /// <summary>
        /// The re-added group is a copy of the backup taken first: tell L2, so a
        /// later restore of that backup is refused as copy-exists even after the
        /// ship changes (asked of L2 on 30 Nov; until L2 publishes the slot, "none").
        /// </summary>
        private string Lineage(string archiveId, List<long> newIds)
        {
            var slot = AppDomain.CurrentDomain.GetData(LineageSlot) as Action<string, long[]>;
            if (slot == null)
            {
                return "none";
            }

            try
            {
                slot(archiveId, newIds.ToArray());
                return "told";
            }
            catch (Exception error)
            {
                _report.Write("step-error", "step", "lineage", "error", error.GetType().Name, "message", error.Message);
                return "error";
            }
        }

        /// <summary>
        /// L2-12 block refresh, after the remap and before the re-add. L2's apply slot
        /// refreshes each builder now and returns its row (preferred: the receipt can
        /// count it); else the tag-only refresh slot (L2 refreshes at grid Init). Both
        /// do nothing unless the owner enabled refresh. Never both.
        /// </summary>
        private string Refresh(List<MyObjectBuilder_CubeGrid> builders)
        {
            var apply = AppDomain.CurrentDomain.GetData(RefreshApplySlot) as Func<object, string, IDictionary<string, object>>;
            var tag = AppDomain.CurrentDomain.GetData(RefreshSlot) as Action<object[]>;
            try
            {
                if (apply != null)
                {
                    long fixedInventories = 0, overfills = 0, swaps = 0;
                    foreach (var builder in builders)
                    {
                        var row = apply(builder, "fix-ship");
                        fixedInventories += Count(row, "inventoriesFixed");
                        overfills += Count(row, "overfills");
                        swaps += Count(row, "swaps");
                    }

                    var text = "applied:" + fixedInventories.ToString(CultureInfo.InvariantCulture) + "/" + overfills.ToString(CultureInfo.InvariantCulture)
                        + "/" + swaps.ToString(CultureInfo.InvariantCulture);
                    _report.Write("fix-refresh", "mode", "apply", "inventoriesFixed", fixedInventories, "overfills", overfills, "swaps", swaps);
                    return text;
                }

                if (tag != null)
                {
                    tag(builders.ToArray());
                    _report.Write("fix-refresh", "mode", "tag", "grids", builders.Count);
                    return "tagged";
                }
            }
            catch (Exception error)
            {
                // A refresh is a bonus: the ship still goes back as it was.
                _report.Write("step-error", "step", "fix-refresh", "error", error.GetType().Name, "message", error.Message);
                return "error";
            }

            return "none";
        }

        private static long Count(IDictionary<string, object> row, string key)
        {
            object value;
            if (row == null || !row.TryGetValue(key, out value) || value == null)
            {
                return 0;
            }

            long number;
            return long.TryParse(Convert.ToString(value, CultureInfo.InvariantCulture), NumberStyles.Integer, CultureInfo.InvariantCulture, out number) ? number : 0;
        }

        private void Finish(FixJob job, bool ok, string text, string detail)
        {
            if (job.Stage == FixStage.Done)
            {
                return;
            }

            job.Stage = FixStage.Done;
            EndLease(job);
            detail = detail.Length > 480 ? detail.Substring(0, 480) : detail;
            _report.Write(ok ? "fix-done" : "fix-refused", "requestId", job.Context.RequestId, "root", job.RootId, "detail", detail, "ms", NowMs() - job.StartedMs);
            if (ok)
            {
                job.Context.Reply(text, detail);
            }
            else
            {
                job.Context.Fail(text, detail);
            }
        }

        private static string LostText(FixJob job)
        {
            return "The ship could not be put back. Your backup " + (job.ArchiveId ?? "?") + " is safe: ask an admin to restore it.";
        }

        private void Refused(CommandContext context, Verdict verdict, long entityId, string stage)
        {
            _report.Write("ship-refused", "requestId", context.RequestId, "command", context.Command, "grid", entityId, "reason", verdict.Code, "stage", stage);
            context.Fail(verdict.Text, verdict.Code + ";grid=" + Id(entityId));
        }

        // ---- Convert respawn ship ----------------------------------------

        private void KeepShip(CommandContext context)
        {
            long identity;
            long entityId;
            if (!Identity(context, out identity))
            {
                return;
            }

            if (!PanelDefaults.TryEntityId(context.Arguments, out entityId))
            {
                context.Fail("Usage: !panel keep <gridId> (the number from !panel grids).", "bad-argument");
                return;
            }

            string refusal;
            var root = PanelGrids.Find(entityId, identity, out refusal);
            if (root == null)
            {
                context.Fail(refusal == "grid-gone" ? "That grid no longer exists." : "That grid is not yours.", refusal + ";grid=" + Id(entityId));
                return;
            }

            var grids = PanelGroup.Physical(root);
            Verdict verdict;
            var targets = KeepRules.Targets(identity, PanelGroup.Facts(grids, identity).Members, out verdict);
            if (targets == null)
            {
                Refused(context, verdict, entityId, "check");
                return;
            }

            var ledger = Ledger();
            var now = DateTimeOffset.UtcNow.ToUnixTimeSeconds();
            var wait = ledger.WaitSeconds(context.ActorSteamId, now, _keepHours);
            if (wait > 0)
            {
                context.Fail("You can keep one respawn ship every " + N(_keepHours) + " h. Try again in " + KeepLedger.WaitText(wait) + ".",
                    "keep-limit;wait=" + wait.ToString(CultureInfo.InvariantCulture) + ";grid=" + Id(entityId));
                return;
            }

            var cleared = new List<string>();
            foreach (var target in targets)
            {
                MyEntity entity;
                var grid = MyEntities.TryGetEntityById(target.EntityId, out entity) ? entity as IMyCubeGrid : null;
                if (grid != null)
                {
                    grid.IsRespawnGrid = false;
                    if (!grid.IsRespawnGrid)
                    {
                        cleared.Add(Id(target.EntityId));
                    }
                }
            }

            if (cleared.Count == 0)
            {
                context.Fail("The ship could not be changed.", "keep-not-cleared;grid=" + Id(entityId));
                return;
            }

            if (_keepHours > 0)
            {
                ledger.Record(context.ActorSteamId, now, _keepHours);
                SaveLedger(ledger);
            }

            var text = KeepRules.DoneText(root.DisplayName, cleared.Count);
            Keep(context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpKeep,
                Status = HeimdallPanelMessage.StatusOk,
                Text = text,
                Meta = "grid=" + Id(entityId) + ";cleared=" + string.Join(",", cleared.ToArray()) + ";limitHours=" + N(_keepHours)
            });
            _report.Write("keep-done", "requestId", context.RequestId, "identity", identity, "grid", entityId, "cleared", string.Join(",", cleared.ToArray()), "limitHours", _keepHours);
            context.Reply(text, "kept;grids=" + string.Join(",", cleared.ToArray()));
        }

        /// <summary>Beside the world, so it moves with the world and survives restarts.</summary>
        private static string LedgerPath()
        {
            var session = MySession.Static;
            return session == null || string.IsNullOrEmpty(session.CurrentPath) ? null : Path.Combine(session.CurrentPath, "Heimdall", "panel-keep.txt");
        }

        private KeepLedger Ledger()
        {
            if (_ledger != null)
            {
                return _ledger;
            }

            var path = LedgerPath();
            string text = null;
            try
            {
                if (path != null && File.Exists(path))
                {
                    text = File.ReadAllText(path);
                }
            }
            catch (Exception error)
            {
                _report.Write("step-error", "step", "keep-ledger-read", "error", error.GetType().Name, "message", error.Message);
            }

            _ledger = KeepLedger.Parse(text);
            return _ledger;
        }

        private void SaveLedger(KeepLedger ledger)
        {
            var path = LedgerPath();
            if (path == null)
            {
                return;
            }

            try
            {
                Directory.CreateDirectory(Path.GetDirectoryName(path));
                var temp = path + ".tmp";
                File.WriteAllText(temp, ledger.Serialize());
                if (File.Exists(path))
                {
                    File.Replace(temp, path, null);
                }
                else
                {
                    File.Move(temp, path);
                }
            }
            catch (Exception error)
            {
                _report.Write("step-error", "step", "keep-ledger-write", "error", error.GetType().Name, "message", error.Message);
            }
        }

        // ---- lab (a lab build's inject directory only) ----------------------

        /// <summary>
        /// Lab kinds for the L7-02 live proof: <c>respawn</c> marks grids as respawn
        /// ships, <c>push</c> sets a grid moving (a ship that will not stop),
        /// <c>state</c> reports grids, <c>save</c> saves the world.
        /// </summary>
        private bool LabShipEntry(string kind, string file, Dictionary<string, object> entry)
        {
            if (kind != "respawn" && kind != "push" && kind != "state" && kind != "save" && kind != "grind")
            {
                return false;
            }

            if (kind == "save")
            {
                var saved = MyAPIGateway.Session.Save();
                _report.Write("lab-saved", "file", file, "saved", saved, "path", MySession.Static != null ? MySession.Static.CurrentPath : string.Empty);
                return true;
            }

            var ids = new List<long>();
            foreach (var part in Text(entry, "grids").Split(','))
            {
                long id;
                if (long.TryParse(part, NumberStyles.None, CultureInfo.InvariantCulture, out id))
                {
                    ids.Add(id);
                }
            }

            var rows = new List<string>();
            foreach (var id in ids)
            {
                MyEntity entity;
                var grid = MyEntities.TryGetEntityById(id, out entity) ? entity as MyCubeGrid : null;
                if (grid == null || grid.MarkedForClose)
                {
                    rows.Add(Id(id) + ":gone");
                    continue;
                }

                if (kind == "respawn")
                {
                    ((IMyCubeGrid)grid).IsRespawnGrid = true;
                }
                else if (kind == "grind")
                {
                    // "The player changes one block": raze one armour block whose removal keeps the grid whole.
                    var blocks = new List<IMySlimBlock>();
                    ((IMyCubeGrid)grid).GetBlocks(blocks, b => b.FatBlock == null);
                    foreach (var block in blocks)
                    {
                        if (!((IMyCubeGrid)grid).WillRemoveBlockSplitGrid(block))
                        {
                            ((IMyCubeGrid)grid).RazeBlock(block.Position);
                            break;
                        }
                    }
                }
                else if (kind == "push" && grid.Physics != null && !grid.IsStatic)
                {
                    // Gentle: a fast push can ram a neighbour in the lab world and break the ship apart.
                    grid.Physics.LinearVelocity = new Vector3(2, 0, 0);
                    grid.Physics.AngularVelocity = new Vector3(0.15f, 0, 0);
                }

                var center = grid.PositionComp.WorldAABB.Center;
                var speed = grid.Physics != null ? grid.Physics.LinearVelocity.Length() : 0f;
                var spin = grid.Physics != null ? grid.Physics.AngularVelocity.Length() : 0f;
                rows.Add(Id(id) + ":blocks=" + N(grid.BlocksCount) + ":respawn=" + (grid.IsRespawnGrid ? "1" : "0") + ":static=" + (grid.IsStatic ? "1" : "0")
                    + ":x=" + center.X.ToString("0.0", CultureInfo.InvariantCulture) + ":y=" + center.Y.ToString("0.0", CultureInfo.InvariantCulture)
                    + ":z=" + center.Z.ToString("0.0", CultureInfo.InvariantCulture) + ":speed=" + speed.ToString("0.00", CultureInfo.InvariantCulture)
                    + ":spin=" + spin.ToString("0.00", CultureInfo.InvariantCulture) + ":owners=" + string.Join("+", grid.BigOwners.ConvertAll(o => o.ToString(CultureInfo.InvariantCulture)).ToArray()));
            }

            _report.Write("lab-" + kind, "file", file, "grids", string.Join("|", rows.ToArray()));
            return true;
        }

        private static string Id(long value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }
    }
}

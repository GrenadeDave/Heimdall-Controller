using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Text;
using Heimdall.Native.Probe;
using Heimdall.Native.Shared;
using Heimdall.Native.Shared.Engine;
using Sandbox.Game.Entities;
using Sandbox.ModAPI;
using VRage;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRageMath;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// Archive-first cleanup on the game thread.
    ///
    ///   observe  -> a heimdall.cleanup.observation (the F18 contract, Probe's own
    ///               writer) whose groups carry the fingerprint-v1 structure digest
    ///               as manifestSha256 and whose archives come from this vault.
    ///   cleanup  -> executes a plan the harness built from the Rust preview:
    ///               mode "dry-run" (default): revalidate only, write nothing but the report;
    ///               mode "archive": revalidate, then capture and verify one archive per subject;
    ///               mode "remove": revalidate, then remove only subjects whose preview
    ///                              action is archive-before-removal with a verified archive,
    ///                              or (L2-24) "remove" with not-a-player-grid: an NPC or
    ///                              unowned group, never archived, removed directly.
    ///
    /// L2-24 (owner's rules): only player grids are archived (a member's owner kind is
    /// "player" when one of its big owners has a Steam account, else "npc"), and an
    /// economy trade station (an NPC faction's station grid) is never touched.
    ///
    /// Revalidation before every action: the live group still has exactly the
    /// previewed members, nobody is seated, no owner is online, no online player
    /// is within the policy's minimum distance, and no member is in transfer.
    /// </summary>
    internal sealed partial class BackupRunner
    {
        // ------------------------------------------------------------------
        // remove-restored (lab only): undo one restore so a cold/warm comparison
        // can restore the same archive again in one session.
        // ------------------------------------------------------------------

        private IEnumerator RemoveRestored(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            string archiveId = Vault.Str(command, "archiveId");
            string requestId = Vault.Str(command, "requestId");
            string path = Vault.JournalPath(_root, archiveId, requestId);
            Dictionary<string, object> journal = Vault.ReadJson(path);
            if (journal == null) { Refuse(result, "journal-missing", "no restore journal for this request"); yield break; }
            List<long> ids = Vault.Longs(journal, "spawnedEntityIds");
            // A restored grid can split (damage, a physics hitch on a loaded host) into
            // pieces with new entity ids. Those pieces are part of this restore too:
            // closing only the journaled ids would leave them in the world (G3, run 1).
            List<long> split;
            int splitPieces = 0;
            if (_splits.TryGetValue(archiveId + "/" + requestId, out split))
            {
                foreach (long id in split) if (!ids.Contains(id)) { ids.Add(id); splitPieces++; }
                journal["splitEntityIds"] = split.ConvertAll(delegate (long v) { return (object)v.ToString(CultureInfo.InvariantCulture); });
            }

            result["splitPieces"] = splitPieces;
            var watch = Stopwatch.StartNew();
            foreach (IMyCubeGrid grid in PresentGrids(ids)) grid.Close();
            Expect(ids, false, "remove-restored " + archiveId + "/" + requestId);
            result["closeGameThreadMs"] = watch.Elapsed.TotalMilliseconds;
            yield return null;
            journal["state"] = "removed";
            journal["removedUnixMs"] = NowMs();
            Vault.WriteAtomic(path, BackupPlugin.Json(journal));
            result["remaining"] = PresentGrids(ids).Count;
            result["outcome"] = PresentGrids(ids).Count == 0 ? "removed" : "remove-incomplete";
        }

        // Per process, not per runner: each job gets its own runner, and a later restore
        // must still see the pieces an earlier one split into (game thread only).
        private static readonly Dictionary<string, List<long>> _splits = new Dictionary<string, List<long>>();

        /// <summary>The pieces this session saw a restore's grids split into.</summary>
        private static IEnumerable<long> SplitPieces(string archiveId, string requestId)
        {
            List<long> pieces;
            return _splits.TryGetValue(archiveId + "/" + requestId, out pieces) ? new List<long>(pieces) : null;
        }

        /// <summary>
        /// Follows grid splits from a restore's (or a descendant's) grids and their pieces.
        /// L2-13: each new piece is also written to the journal's splitEntityIds, so the
        /// lineage check still sees it after a restart (RestoreGuard.ReadJournals), and
        /// BackupLineage.Rearm subscribes again to the live grids after a restart.
        /// Game thread.
        /// </summary>
        internal static void TrackSplits(string key, List<IMyCubeGrid> grids, string journalPath)
        {
            List<long> pieces;
            if (!_splits.TryGetValue(key, out pieces)) { pieces = new List<long>(); _splits[key] = pieces; }
            Action<IMyCubeGrid, IMyCubeGrid> onSplit = null;
            onSplit = delegate (IMyCubeGrid original, IMyCubeGrid piece)
            {
                if (piece == null || pieces.Contains(piece.EntityId)) return;
                pieces.Add(piece.EntityId);
                piece.OnGridSplit += onSplit;
                PersistSplit(journalPath, piece.EntityId);
            };
            foreach (IMyCubeGrid grid in grids) grid.OnGridSplit += onSplit;
        }

        private static void PersistSplit(string journalPath, long piece)
        {
            if (journalPath == null) return;
            try
            {
                Dictionary<string, object> journal = Vault.ReadJson(journalPath);
                if (journal == null) return;
                List<long> split = Vault.Longs(journal, "splitEntityIds");
                if (split.Contains(piece)) return;
                split.Add(piece);
                journal["splitEntityIds"] = split.ConvertAll(delegate (long v) { return (object)v.ToString(CultureInfo.InvariantCulture); });
                Vault.WriteAtomic(journalPath, BackupPlugin.Json(journal));
            }
            catch (Exception)
            {
                // The in-memory list still has the piece for this session.
            }
        }

        private IEnumerator Collect(Dictionary<string, object> result)
        {
            var watch = Stopwatch.StartNew();
            GC.Collect();
            GC.WaitForPendingFinalizers();
            result["gcMs"] = watch.Elapsed.TotalMilliseconds;
            result["outcome"] = "ok";
            yield break;
        }

        private IEnumerator AwaitFile(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            string path = Vault.Str(command, "path");
            int limit;
            if (!int.TryParse(Vault.Str(command, "timeoutFrames") ?? "3600", out limit)) limit = 3600;
            int frames = 0;
            while (!File.Exists(path) && frames < limit)
            {
                frames++;
                yield return null;
            }

            result["path"] = path;
            result["frames"] = frames;
            result["outcome"] = File.Exists(path) ? "ok" : "timeout";
        }

        // ------------------------------------------------------------------
        // observe
        // ------------------------------------------------------------------

        private IEnumerator Observe(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            var watch = Stopwatch.StartNew();
            string path = Vault.Str(command, "path");
            GridLinkTypeEnum link = Link(Vault.Str(command, "linkType"));
            long now = NowMs();
            var observation = new CleanupObservation
            {
                ClusterId = Vault.Str(command, "clusterId") ?? "cluster-unknown",
                FreshForMs = 600000,
                CapturedAtUnixMs = now,
                Source = new CleanupObservationSource
                {
                    NodeId = Vault.Str(command, "nodeId") ?? "node-l2",
                    SessionId = "session:" + MyAPIGateway.Session.CurrentPath,
                    WorldPath = MyAPIGateway.Session.CurrentPath,
                    WorldId = MyAPIGateway.Session.Name,
                    Engine = "keen-ds",
                    Plugin = "Heimdall.Native.Backup " + typeof(BackupRunner).Assembly.GetName().Version,
                    ThreadId = System.Threading.Thread.CurrentThread.ManagedThreadId,
                    ThreadName = System.Threading.Thread.CurrentThread.Name ?? "unnamed",
                    ElapsedPlayTimeMs = (long)MyAPIGateway.Session.ElapsedPlayTime.TotalMilliseconds,
                    SimulationFrame = Frame(),
                },
            };

            foreach (string signal in new[] { "ownership|engine.BigOwners", "power|engine.ResourceDistributor.ResourceState", "presence|engine.Players.GetPlayers", "authority|engine.IMyCubeGrid.IsBlockTrasferInProgress" })
            {
                string[] parts = signal.Split('|');
                observation.Signals.Add(new CleanupSignal { Id = parts[0], Source = parts[1], ObservedAtUnixMs = now, StaleAfterMs = 600000 });
            }

            observation.Providers.Add(new CleanupProvider { Id = "scrapyard-scrap-beacon", State = "unavailable", Detail = "no verified Scrap Beacon adapter is present in this build" });
            observation.Unverified.Add("activity: no native per-grid activity source; lastActivityUnixMs is null");
            observation.Unverified.Add("build-age: no native build timestamp; builtAtUnixMs is null");
            observation.Unverified.Add("faction-ownership: the ownership filter uses BigOwners; factionTags lists their factions for exemptions only");
            observation.Unverified.Add("grouping: " + link + " grid groups");
            observation.Unverified.Add("manifest: manifestSha256 is the heimdall.grid.structure/1 digest");

            // Budget, F18 defaults: at most maxGrids grids and maxBlocks blocks per pass.
            // A group that does not fit is left out whole (never half-observed), the
            // snapshot is marked truncated, and nextOffset lets the next pass start
            // where this one stopped so large worlds are covered round-robin.
            long maxBlocks = Convert.ToInt64(Vault.Str(command, "maxBlocks") ?? "20000", CultureInfo.InvariantCulture);
            long maxGrids = Convert.ToInt64(Vault.Str(command, "maxGrids") ?? "128", CultureInfo.InvariantCulture);
            // L2-24b: stations first; a group holding one is split so docked ships are their own subjects.
            bool stationsKnown;
            HashSet<long> stations = EconomyStations(out stationsKnown);
            // L2-28: the policy's exemption lists (from the cleanup job); exempt NPC grids split too.
            List<string> exemptFactions = Strings(command, "exemptFactions");
            List<string> exemptGridNames = Strings(command, "exemptGridNames");
            List<string> ignoredTags = IgnoredExemptTags(exemptFactions);
            if (ignoredTags.Count > 0)
            {
                observation.Unverified.Add("exempt faction tags held by a player faction are ignored: " + string.Join(", ", ignoredTags.ToArray()));
                result["exemptTagsIgnored"] = ignoredTags;
            }

            List<List<IMyCubeGrid>> all = CleanupGroups(link, SplitPoints(stations, exemptFactions, exemptGridNames));
            all.Sort(delegate (List<IMyCubeGrid> a, List<IMyCubeGrid> b) { return string.CompareOrdinal(SubjectId(a), SubjectId(b)); });
            int offset = Convert.ToInt32(Vault.Str(command, "offset") ?? "0", CultureInfo.InvariantCulture);
            if (all.Count > 0) offset = ((offset % all.Count) + all.Count) % all.Count;
            long budgetBlocks = 0, budgetGrids = 0;
            int skipped = 0, firstSkipped = -1;
            var selected = new List<List<IMyCubeGrid>>();
            for (int k = 0; k < all.Count; k++)
            {
                int index = (offset + k) % all.Count;
                List<IMyCubeGrid> candidate = all[index];
                long blocksHere = 0;
                foreach (IMyCubeGrid grid in candidate) blocksHere += ((MyCubeGrid)grid).BlocksCount;
                if (budgetBlocks + blocksHere > maxBlocks || budgetGrids + candidate.Count > maxGrids)
                {
                    skipped++;
                    if (firstSkipped < 0) firstSkipped = index;
                    continue;
                }

                budgetBlocks += blocksHere;
                budgetGrids += candidate.Count;
                selected.Add(candidate);
            }

            observation.Cost.Truncated = skipped > 0;
            if (skipped > 0) observation.Unverified.Add("snapshot is truncated; the preview is not a complete population (" + skipped.ToString(CultureInfo.InvariantCulture) + " groups over budget)");
            result["budget"] = new Dictionary<string, object>
            {
                { "maxBlocks", maxBlocks }, { "maxGrids", maxGrids }, { "offset", offset },
                { "groupsInWorld", all.Count }, { "groupsObserved", selected.Count }, { "groupsSkipped", skipped },
                { "blocksObserved", budgetBlocks }, { "gridsObserved", budgetGrids },
                { "nextOffset", firstSkipped >= 0 ? firstSkipped : 0 }, { "truncated", skipped > 0 },
            };

            if (!stationsKnown) observation.Unverified.Add("economy stations could not be listed; every NPC-owned grid is reported as a station (held)");
            result["economyStations"] = stations.Count;
            ConcealLink conceal = ConcealLink.Current;
            int concealedMembers = 0;
            foreach (List<IMyCubeGrid> group in selected)
            {
                var shape = EngineGridReader.FromLive(group, EngineGridReader.SteamOwner);
                GridFingerprint.StructureResult structure = GridFingerprint.Structure(shape);
                var entry = new CleanupGroup { Id = SubjectId(group), ManifestSha256 = structure.Digest };
                var slims = new List<IMySlimBlock>();
                foreach (IMyCubeGrid grid in group)
                {
                    slims.Clear();
                    grid.GetBlocks(slims, null);
                    observation.Cost.BlocksRead += slims.Count;
                    Vector3D p = grid.WorldMatrix.Translation;
                    CleanupOwner owner = Owner(grid);
                    // L2-33: a concealed grid's power distributor stops updating, so its power is
                    // the Conceal plugin's snapshot from conceal time (null = unknown, held).
                    bool concealed = conceal.IsConcealed(grid.EntityId);
                    if (concealed) concealedMembers++;
                    entry.Members.Add(new CleanupMember
                    {
                        GridId = Id(grid.EntityId),
                        Position = new[] { p.X, p.Y, p.Z },
                        Owner = owner,
                        EconomyStation = stations.Contains(grid.EntityId) || (!stationsKnown && owner.Kind == "npc"),
                        FactionTags = FactionTagsOf(grid),
                        Name = NameOf(grid),
                        Powered = ConcealLink.ObservedPower(concealed, concealed ? conceal.PowerAtConceal(grid.EntityId) : null, concealed ? null : Powered(grid)),
                        Concealed = concealed ? (bool?)true : null,
                        Blocks = slims.Count,
                        Occupied = Occupied(new List<IMyCubeGrid> { grid }),
                        InTransfer = grid.IsBlockTrasferInProgress,
                    });
                }

                observation.Groups.Add(entry);
            }

            // L2-33: only when concealment is loaded, so an observation without it is unchanged.
            if (conceal.Present) result["concealedMembers"] = concealedMembers;
            if (concealedMembers > 0)
            {
                observation.Unverified.Add("concealment: " + concealedMembers.ToString(CultureInfo.InvariantCulture) + " grids are concealed; their power is the snapshot from conceal time, or unknown without one");
            }

            var floating = new HashSet<IMyEntity>();
            MyAPIGateway.Entities.GetEntities(floating, e => e is MyFloatingObject && !e.Closed && !e.MarkedForClose);
            foreach (IMyEntity entity in floating)
            {
                var item = (MyFloatingObject)entity;
                Vector3D p = entity.WorldMatrix.Translation;
                observation.Items.Add(new CleanupItem
                {
                    Id = Id(entity.EntityId),
                    Subtype = item.ItemDefinition == null ? "unknown" : item.ItemDefinition.Id.SubtypeName,
                    Position = new[] { p.X, p.Y, p.Z },
                    Owner = new CleanupOwner { Kind = "unowned", Source = "engine" },
                });
            }

            foreach (IMyPlayer player in OnlinePlayers())
            {
                if (player.Character == null) continue;
                Vector3D p = player.GetPosition();
                observation.Players.Add(new CleanupPlayer { Id = Id(player.IdentityId), Position = new[] { p.X, p.Y, p.Z } });
            }

            // Verified archives in this vault, as the F17 archive-before-removal gate expects.
            string vault = Path.Combine(_root, "vault");
            if (Directory.Exists(vault))
            {
                foreach (string dir in Directory.GetDirectories(vault))
                {
                    Dictionary<string, object> manifest = Vault.ReadJson(Path.Combine(dir, "manifest.json"));
                    if (manifest == null || Vault.Str(manifest, "subjectId") == null) continue;
                    observation.Archives.Add(new CleanupArchive
                    {
                        SubjectId = Vault.Str(manifest, "subjectId"),
                        ArchiveId = Vault.Str(manifest, "archiveId"),
                        ManifestSha256 = Vault.Str(manifest, "structureDigest"),
                        Verified = Vault.Bool(manifest, "verified"),
                        ArchivedAtUnixMs = Convert.ToInt64(Vault.Str(manifest, "createdUnixMs") ?? "0", CultureInfo.InvariantCulture),
                    });
                }
            }

            observation.Cost.GridsRead = 0;
            foreach (CleanupGroup g in observation.Groups) observation.Cost.GridsRead += g.Members.Count;
            observation.Cost.FloatingItemsRead = observation.Items.Count;
            observation.Cost.PlayersRead = observation.Players.Count;
            observation.Cost.Limits.MaxGrids = maxGrids;
            observation.Cost.Limits.MaxBlocks = maxBlocks;
            observation.Cost.EngineReads.Add("MyAPIGateway.GridGroups.GetGroup(" + link + ")");
            observation.Cost.EngineReads.Add("IMyCubeGrid.GetBlocks");
            observation.Cost.EngineReads.Add("IMyCubeGrid.BigOwners");
            observation.Cost.EngineReads.Add("IMyCubeGrid.ResourceDistributor.ResourceState");
            observation.Cost.EngineReads.Add("IMyShipController.Pilot");
            observation.Cost.EngineReads.Add("MyAPIGateway.Players.GetPlayers");
            observation.Cost.ElapsedMs = (long)watch.Elapsed.TotalMilliseconds;
            Vault.WriteAtomic(path, observation.ToJson());

            result["path"] = path;
            result["groups"] = observation.Groups.Count;
            result["archives"] = observation.Archives.Count;
            result["players"] = observation.Players.Count;
            result["gameThreadMs"] = watch.Elapsed.TotalMilliseconds;
            result["outcome"] = "ok";
            yield break;
        }

        /// <summary>
        /// L2-24 / L9-10: the member's owner kind (RestoreGuard.OwnerKind). "npc" only when every big
        /// owner is a Keen NPC identity and no player built a block; an owner Keen removed, or any
        /// error, is "unknown" (archived). Before L2-24 only IsNpcSpawnedGrid made a grid "npc".
        /// </summary>
        private static CleanupOwner Owner(IMyCubeGrid grid)
        {
            List<long> owners = grid.BigOwners;
            long builder = 0;
            string source;
            string kind = RestoreGuard.OwnerKind(owners, IsSteamIdentity, IsNpcIdentity, delegate { builder = PlayerBuilder(grid); return builder != 0; }, out source);
            var ids = new List<string>();
            if (owners != null) foreach (long id in owners) ids.Add(Id(id));
            if (ids.Count == 0 && builder != 0) ids.Add(Id(builder));
            return new CleanupOwner { Kind = kind, Id = ids.Count == 0 ? null : string.Join(",", ids.ToArray()), Source = source };
        }

        /// <summary>
        /// L2-26: the faction tags of the grid's big owners, sorted, without duplicates ([] when
        /// none is in a faction). Null when they can't be read: exemptions then hold the group.
        /// L2-28 (L9-13 #8): NPC factions only (IsEveryoneNpc); a player faction's tag is never
        /// reported, so an exempt tag a player faction uses matches nothing.
        /// </summary>
        internal static List<string> FactionTagsOf(IMyCubeGrid grid)
        {
            try
            {
                var tags = new List<string>();
                if (grid.BigOwners == null) return tags;
                if (MyAPIGateway.Session == null || MyAPIGateway.Session.Factions == null) return null;
                foreach (long owner in grid.BigOwners)
                {
                    IMyFaction faction = MyAPIGateway.Session.Factions.TryGetPlayerFaction(owner);
                    if (faction != null && faction.Tag != null && faction.IsEveryoneNpc() && !tags.Contains(faction.Tag)) tags.Add(faction.Tag);
                }

                tags.Sort(StringComparer.Ordinal);
                return tags;
            }
            catch (Exception)
            {
                return null;
            }
        }

        /// <summary>
        /// L2-28 (L9-13 #7): the NPC grids an exemption list matches. Cleanup subjects are split at
        /// them like at a station (L2-24b), so only the exempt grid's own mechanical part is held and
        /// a player's grid locked onto it is judged on its own.
        /// </summary>
        internal static HashSet<long> ExemptNpcGrids(List<string> factions, List<string> names)
        {
            var set = new HashSet<long>();
            if (factions.Count == 0 && names.Count == 0) return set;
            var entities = new HashSet<IMyEntity>();
            MyAPIGateway.Entities.GetEntities(entities, e => e is IMyCubeGrid && !e.Closed && !e.MarkedForClose && !IsProjection(e));
            foreach (IMyEntity entity in entities)
            {
                var grid = (IMyCubeGrid)entity;
                if (Owner(grid).Kind != "npc") continue;
                var one = new List<ExemptionMember> { new ExemptionMember { GridId = Id(grid.EntityId), Name = NameOf(grid), FactionTags = FactionTagsOf(grid), Npc = true } };
                string member, detail;
                string code = Exemptions.Hold(factions, names, one, out member, out detail);
                if (code == "exempt-faction" || code == "exempt-grid-name") set.Add(grid.EntityId);
            }

            return set;
        }

        /// <summary>The split points for cleanup subjects: economy stations, then exempt NPC grids.</summary>
        internal static HashSet<long> SplitPoints(HashSet<long> stations, List<string> factions, List<string> names)
        {
            var set = new HashSet<long>(stations);
            set.UnionWith(ExemptNpcGrids(factions, names));
            return set;
        }

        /// <summary>L2-28 (L9-13 #8): exempt tags that belong to a player faction here; they are ignored.</summary>
        internal static List<string> IgnoredExemptTags(List<string> factions)
        {
            var ignored = new List<string>();
            try
            {
                if (MyAPIGateway.Session == null || MyAPIGateway.Session.Factions == null) return ignored;
                foreach (string tag in factions)
                {
                    IMyFaction faction = MyAPIGateway.Session.Factions.TryGetFactionByTag(tag);
                    if (faction != null && !faction.IsEveryoneNpc()) ignored.Add(tag);
                }
            }
            catch (Exception)
            {
            }

            return ignored;
        }

        /// <summary>L2-26: the grid's DisplayName, or null when it can't be read.</summary>
        internal static string NameOf(IMyCubeGrid grid)
        {
            try { return grid.DisplayName; } catch (Exception) { return null; }
        }

        /// <summary>L2-26: the plan's exemption check on the live group, right before acting.</summary>
        private static string ExemptionRefusal(List<string> factions, List<string> names, List<long> members, GridLinkTypeEnum link, HashSet<long> stations, Dictionary<string, object> entry)
        {
            if (factions.Count == 0 && names.Count == 0) return null;
            GridLinkTypeEnum used;
            List<IMyCubeGrid> group = CleanupGroup(members[0], link, stations, out used);
            if (group == null) return "subject-missing";
            var live = new List<ExemptionMember>();
            foreach (IMyCubeGrid grid in group) live.Add(new ExemptionMember { GridId = Id(grid.EntityId), Name = NameOf(grid), FactionTags = FactionTagsOf(grid), Npc = Owner(grid).Kind == "npc" });
            string member, detail;
            string code = Exemptions.Hold(factions, names, live, out member, out detail);
            if (code != null) entry["exemption"] = new Dictionary<string, object> { { "member", member }, { "detail", detail } };
            return code;
        }

        /// <summary>L2-24: a real player's identity (it has a Steam account). NPCs and 0 are not.</summary>
        internal static bool IsSteamIdentity(long identity)
        {
            if (identity == 0 || MyAPIGateway.Players == null) return false;
            return MyAPIGateway.Players.TryGetSteamId(identity) != 0;
        }

        /// <summary>L9-10 #1: Keen's own NPC test. Throws on error (OwnerKind then says "unknown").</summary>
        internal static bool IsNpcIdentity(long identity)
        {
            return identity != 0 && Sandbox.Game.World.MySession.Static.Players.IdentityIsNpc(identity);
        }

        /// <summary>
        /// L2-24 / L9-10: a group is a player grid (archived first, captured by schedules) when any
        /// member is "player" or "unknown". Only all-"npc"/"unowned" groups are removed unarchived.
        /// </summary>
        internal static bool IsPlayerGroup(List<IMyCubeGrid> group)
        {
            foreach (IMyCubeGrid grid in group)
            {
                string kind = Owner(grid).Kind;
                if (kind == "player" || kind == "unknown") return true;
            }

            return false;
        }

        /// <summary>L2-24: the first block builder with a Steam account, or 0.</summary>
        private static long PlayerBuilder(IMyCubeGrid grid)
        {
            var seen = new HashSet<long>();
            var blocks = new List<IMySlimBlock>();
            grid.GetBlocks(blocks, null);
            foreach (IMySlimBlock block in blocks)
            {
                long builder = block.BuiltBy;
                if (builder == 0 || !seen.Add(builder)) continue;
                if (IsSteamIdentity(builder)) return builder;
            }

            return 0;
        }

        /// <summary>
        /// L2-24b: cleanup subjects. Every group of the plan's link type, except that a group
        /// holding an economy station is split into its mechanical parts (RestoreGuard.SplitAtStations):
        /// the station's own grids stay together and are held; a docked ship is its own subject.
        /// </summary>
        internal static List<List<IMyCubeGrid>> CleanupGroups(GridLinkTypeEnum link, HashSet<long> stations)
        {
            var result = new List<List<IMyCubeGrid>>();
            foreach (List<IMyCubeGrid> group in Groups(link)) result.AddRange(SplitAtStation(group, link, stations));
            return result;
        }

        /// <summary>L2-24b: the cleanup subject that holds member, and the link type that forms it.</summary>
        internal static List<IMyCubeGrid> CleanupGroup(long member, GridLinkTypeEnum link, HashSet<long> stations, out GridLinkTypeEnum used)
        {
            used = link;
            List<IMyCubeGrid> group = Group(member, link);
            if (group == null) return null;
            List<List<IMyCubeGrid>> parts = SplitAtStation(group, link, stations);
            if (parts.Count == 1) return parts[0];
            used = GridLinkTypeEnum.Mechanical;
            foreach (List<IMyCubeGrid> part in parts) foreach (IMyCubeGrid grid in part) if (grid.EntityId == member) return part;
            return null;
        }

        private static List<List<IMyCubeGrid>> SplitAtStation(List<IMyCubeGrid> group, GridLinkTypeEnum link, HashSet<long> stations)
        {
            if (link == GridLinkTypeEnum.Mechanical || stations == null || stations.Count == 0) return new List<List<IMyCubeGrid>> { group };
            var byId = new Dictionary<long, IMyCubeGrid>();
            var ids = new List<long>();
            foreach (IMyCubeGrid grid in group) { byId[grid.EntityId] = grid; ids.Add(grid.EntityId); }
            List<List<long>> split = RestoreGuard.SplitAtStations(ids, delegate (long id)
            {
                List<IMyCubeGrid> mechanical = Group(id, GridLinkTypeEnum.Mechanical);
                if (mechanical == null) return null;
                var list = new List<long>();
                foreach (IMyCubeGrid grid in mechanical) list.Add(grid.EntityId);
                return list;
            }, stations);
            var parts = new List<List<IMyCubeGrid>>();
            foreach (List<long> part in split)
            {
                var grids = new List<IMyCubeGrid>();
                foreach (long id in part) grids.Add(byId[id]);
                parts.Add(grids);
            }

            return parts;
        }

        /// <summary>
        /// L2-24: the entity ids of every economy trade station, from each faction's Stations list
        /// (StationEntityId). known is false when the list could not be read; callers then hold
        /// every NPC-owned grid (fail closed).
        /// </summary>
        internal static HashSet<long> EconomyStations(out bool known)
        {
            var set = new HashSet<long>();
            known = false;
            try
            {
                IMyFactionCollection factions = MyAPIGateway.Session == null ? null : MyAPIGateway.Session.Factions;
                if (factions == null) return set;
                foreach (IMyFaction faction in factions.Factions.Values)
                {
                    if (faction == null) continue;
                    foreach (IMyFactionStation station in faction.Stations)
                        if (station != null && station.StationEntityId != 0) set.Add(station.StationEntityId);
                }

                known = true;
            }
            catch (Exception)
            {
                known = false;
            }

            return set;
        }

        /// <summary>A plan's reasons are the Controller's {code, ...} objects or plain code strings.</summary>
        private static bool HasReason(Dictionary<string, object> candidate, string code)
        {
            foreach (Dictionary<string, object> reason in Vault.List(candidate, "reasons"))
                if (Vault.Str(reason, "code") == code) return true;
            foreach (string reason in Strings(candidate, "reasons"))
                if (reason == code) return true;
            return false;
        }

        private static bool? Powered(IMyCubeGrid grid)
        {
            try
            {
                var distributor = grid.ResourceDistributor;
                if (distributor == null) return false;
                MyResourceStateEnum state = distributor.ResourceState;
                return state != MyResourceStateEnum.NoPower && state != MyResourceStateEnum.Disconnected &&
                       state != MyResourceStateEnum.Disrupted && state != MyResourceStateEnum.OverloadBlackout;
            }
            catch (Exception)
            {
                return null;
            }
        }

        private static List<IMyPlayer> OnlinePlayers()
        {
            var players = new List<IMyPlayer>();
            MyAPIGateway.Players.GetPlayers(players, p => !p.IsBot);
            return players;
        }

        // ------------------------------------------------------------------
        // cleanup
        // ------------------------------------------------------------------

        /// <summary>L2-33: one candidate's concealment lease; an archive or removal takes seconds.</summary>
        private const int CleanupLeaseSeconds = 300;

        private IEnumerator Cleanup(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            Dictionary<string, object> plan = Vault.ReadJson(Vault.Str(command, "plan"));
            if (plan == null) { Refuse(result, "plan-missing", "no cleanup plan"); yield break; }
            string runId = Vault.Str(plan, "runId");
            if (!Vault.IsSafeId(runId)) { Refuse(result, "plan-invalid", "runId must be a safe id"); yield break; }
            string mode = Vault.Str(plan, "mode") ?? "dry-run";
            if (mode != "dry-run" && mode != "archive" && mode != "remove") { Refuse(result, "plan-invalid", "unknown mode " + mode); yield break; }
            GridLinkTypeEnum link = Link(Vault.Str(plan, "linkType"));
            double minDistance = Convert.ToDouble(Vault.Str(plan, "minPlayerDistanceM") ?? "0", CultureInfo.InvariantCulture);
            result["runId"] = runId;
            result["mode"] = mode;

            var entries = new List<object>();
            int index = 0, archived = 0, removed = 0, skipped = 0, notArchived = 0;
            bool stationsKnown;
            HashSet<long> stations = EconomyStations(out stationsKnown);
            // L2-26: the policy's exemptions, checked again on the live group before each action.
            List<string> exemptFactions = Strings(plan, "exemptFactions");
            List<string> exemptGridNames = Strings(plan, "exemptGridNames");
            // L2-28: the same split points as the observation, so live subjects match the plan.
            HashSet<long> split = SplitPoints(stations, exemptFactions, exemptGridNames);
            List<string> ignoredTags = IgnoredExemptTags(exemptFactions);
            if (ignoredTags.Count > 0) result["exemptTagsIgnored"] = ignoredTags;
            foreach (Dictionary<string, object> candidate in Vault.List(plan, "candidates"))
            {
                index++;
                string subject = Vault.Str(candidate, "subjectId");
                var members = new List<long>();
                foreach (string id in Strings(candidate, "members")) members.Add(Convert.ToInt64(id, CultureInfo.InvariantCulture));
                var entry = new Dictionary<string, object>
                {
                    { "subjectId", subject },
                    { "members", IdList(members) },
                    { "previewAction", Vault.Str(candidate, "action") },
                    { "previewReasons", candidate.ContainsKey("reasons") ? candidate["reasons"] : null },
                };
                entries.Add(entry);

                GridLinkTypeEnum used;
                CleanupGroup(members.Count == 0 ? 0 : members[0], link, split, out used);
                entry["linkType"] = used.ToString();
                string refusal = Revalidate(members, subject, link, split, minDistance, entry);
                // L2-24: an economy station is never acted on, whatever the plan says. Fail closed
                // when the station list can't be read.
                if (refusal == null)
                {
                    if (!stationsKnown) refusal = "economy-stations-unknown";
                    else foreach (long id in members) if (stations.Contains(id)) refusal = "economy-station";
                }

                // L2-26: renamed into an exempt name, or joined an exempt faction, since the plan.
                if (refusal == null) refusal = ExemptionRefusal(exemptFactions, exemptGridNames, members, link, split, entry);

                if (refusal != null)
                {
                    entry["decision"] = "skipped";
                    entry["reason"] = refusal;
                    skipped++;
                    continue;
                }

                // L2-24: a group the Rust preview removes without an archive (no player owner).
                bool npcRemoval = Vault.Str(candidate, "action") == "remove" && HasReason(candidate, "not-a-player-grid");
                if (npcRemoval && IsPlayerGroup(CleanupGroup(members[0], link, split, out used)))
                {
                    entry["decision"] = "skipped";
                    entry["reason"] = "became-a-player-grid";
                    skipped++;
                    continue;
                }

                if (mode == "dry-run")
                {
                    entry["decision"] = npcRemoval ? "would-remove" : "would-archive-then-remove";
                    continue;
                }

                if (mode == "archive" && npcRemoval)
                {
                    // Only player grids are backed up (owner's rule).
                    entry["decision"] = "not-archived";
                    entry["reason"] = "not-a-player-grid";
                    notArchived++;
                    continue;
                }

                // L2-33 (CONCEALMENT.md section 5.2): hold the group against concealment, with no
                // reveal, from before the archive or removal until this action has ended. The
                // lease ends by itself when the removal closes the grids. Concealment absent:
                // Skipped, nothing changes.
                ConcealLink.Hold hold = ConcealLink.Current.Lease(members[0], "cleanup " + mode + " " + runId + " " + subject, CleanupLeaseSeconds, false);
                if (hold.Failed)
                {
                    entry["decision"] = "skipped";
                    entry["reason"] = ConcealLink.LeaseFailedReason;
                    skipped++;
                    continue;
                }

                if (hold.Held) entry["concealLease"] = true;
                try
                {
                    if (mode == "remove" && npcRemoval)
                    {
                        var direct = new Dictionary<string, object>();
                        IEnumerator close = RemoveUnarchived(members, link, split, subject, direct);
                        while (close.MoveNext()) yield return null;
                        entry["removeOutcome"] = Vault.Str(direct, "outcome");
                        entry["removedEntityIds"] = direct.ContainsKey("removedEntityIds") ? direct["removedEntityIds"] : null;
                        entry["notArchived"] = "not-a-player-grid";
                        bool closed = Vault.Str(direct, "outcome") == "removed";
                        entry["decision"] = closed ? "removed" : "remove-refused";
                        if (!closed) entry["reason"] = Vault.Str(direct, "reason");
                        if (closed) removed++;
                        yield return null;
                        continue;
                    }

                    if (mode == "archive")
                    {
                        string archiveId = "cl-" + runId + "-" + index.ToString(CultureInfo.InvariantCulture);
                        var sub = new Dictionary<string, object>();
                        IEnumerator capture = Capture(new Dictionary<string, object>
                        {
                            { "entityId", Id(members[0]) },
                            { "archiveId", archiveId },
                            { "linkType", used.ToString() },
                            { "cleanupRunId", runId },
                            { "reason", "cleanup" },
                        }, sub);
                        while (capture.MoveNext()) yield return null;
                        entry["archiveId"] = archiveId;
                        entry["captureOutcome"] = sub.ContainsKey("outcome") ? sub["outcome"] : null;
                        entry["captureTimings"] = sub.ContainsKey("timings") ? sub["timings"] : null;
                        bool ok = Vault.Str(sub, "outcome") == "captured";
                        entry["decision"] = ok ? "archived" : "archive-failed";
                        if (!ok) entry["reason"] = Vault.Str(sub, "reason");
                        if (ok) archived++;
                        yield return null;
                        continue;
                    }

                    // mode == "remove": the Rust gate must have released it with a verified archive.
                    string archive = Vault.Str(candidate, "archiveId");
                    if (Vault.Str(candidate, "action") != "archive-before-removal" || archive == null)
                    {
                        entry["decision"] = "skipped";
                        entry["reason"] = "preview-did-not-release";
                        skipped++;
                        continue;
                    }

                    var removal = new Dictionary<string, object>();
                    IEnumerator remove = Remove(new Dictionary<string, object> { { "archiveId", archive } }, removal);
                    while (remove.MoveNext()) yield return null;
                    entry["archiveId"] = archive;
                    entry["removeOutcome"] = Vault.Str(removal, "outcome");
                    entry["removedEntityIds"] = removal.ContainsKey("removedEntityIds") ? removal["removedEntityIds"] : null;
                    bool gone = Vault.Str(removal, "outcome") == "removed";
                    entry["decision"] = gone ? "removed" : "remove-refused";
                    if (!gone) entry["reason"] = Vault.Str(removal, "reason");
                    if (gone) removed++;
                    yield return null;
                }
                finally
                {
                    ConcealLink.Current.Release(hold);
                }
            }

            var report = new Dictionary<string, object>
            {
                { "schema", "heimdall.backup.cleanup-report/1" },
                { "runId", runId },
                { "mode", mode },
                { "policyId", Vault.Str(plan, "policyId") },
                { "policyRevision", Vault.Str(plan, "policyRevision") },
                { "linkType", link.ToString() },
                { "writtenUnixMs", NowMs() },
                { "candidates", entries },
                { "counts", new Dictionary<string, object> { { "candidates", index }, { "archived", archived }, { "removed", removed }, { "skipped", skipped }, { "notArchived", notArchived } } },
                { "restoreHint", "restore any removed subject with: restore {archiveId, requestId}" },
            };
            string reportPath = Path.Combine(_root, "cleanup", runId + "-" + mode + ".json");
            Vault.WriteAtomic(reportPath, BackupPlugin.Json(report));
            result["report"] = reportPath;
            result["entries"] = entries;
            result["counts"] = report["counts"];
            result["outcome"] = "ok";
        }

        /// <summary>
        /// L2-24: remove an NPC or unowned group the policy matched, with no archive (only player
        /// grids are backed up). The caller has revalidated membership, seats, transfer, players in
        /// range and stations; this re-checks that no member has a player owner, then closes it.
        /// </summary>
        private IEnumerator RemoveUnarchived(List<long> members, GridLinkTypeEnum link, HashSet<long> stations, string subject, Dictionary<string, object> result)
        {
            GridLinkTypeEnum used;
            List<IMyCubeGrid> group = CleanupGroup(members[0], link, stations, out used);
            if (group == null) { Refuse(result, "subject-missing", "the group is not in the world"); yield break; }
            if (IsPlayerGroup(group)) { Refuse(result, "became-a-player-grid", "a member now has a player owner"); yield break; }
            var expected = new HashSet<long>();
            foreach (IMyCubeGrid grid in group) expected.Add(grid.EntityId);
            var watch = Stopwatch.StartNew();
            foreach (IMyCubeGrid grid in group) grid.Close();
            double closeMs = watch.Elapsed.TotalMilliseconds;
            int frames = 0;
            while (frames < CloseWaitFrames)
            {
                bool any = false;
                foreach (long id in expected) if (Exists(id)) any = true;
                if (!any) break;
                frames++;
                yield return null;
            }

            var remaining = new List<object>();
            foreach (long id in expected) if (Exists(id)) remaining.Add(Id(id));
            Expect(expected, false, "cleanup remove " + subject);
            result["removedEntityIds"] = IdList(expected);
            result["remaining"] = remaining;
            result["timings"] = new Dictionary<string, object> { { "closeGameThreadMs", closeMs }, { "framesUntilGone", frames } };
            result["outcome"] = remaining.Count == 0 ? "removed" : "remove-incomplete";
        }

        /// <summary>Null when the subject may be acted on; otherwise the reason it may not.</summary>
        private static string Revalidate(List<long> members, string subject, GridLinkTypeEnum link, HashSet<long> stations, double minDistance, Dictionary<string, object> entry)
        {
            if (members.Count == 0) return "no-members";
            GridLinkTypeEnum used;
            List<IMyCubeGrid> group = CleanupGroup(members[0], link, stations, out used);
            if (group == null) return "subject-missing";
            var live = new HashSet<long>();
            foreach (IMyCubeGrid grid in group) live.Add(grid.EntityId);
            if (!live.SetEquals(members)) return "group-members-changed";
            if (SubjectId(group) != subject) return "group-identity-changed";
            if (Occupied(group)) return "occupied";
            foreach (IMyCubeGrid grid in group) if (grid.IsBlockTrasferInProgress) return "in-transfer";

            var owners = new HashSet<long>();
            foreach (IMyCubeGrid grid in group) if (grid.BigOwners != null) foreach (long owner in grid.BigOwners) owners.Add(owner);

            // Faction-aware: an online member of any owner's faction protects the group too.
            var factionMembers = new HashSet<long>();
            var factionTags = new List<string>();
            foreach (long owner in owners)
            {
                IMyFaction faction = MyAPIGateway.Session.Factions == null ? null : MyAPIGateway.Session.Factions.TryGetPlayerFaction(owner);
                if (faction == null) continue;
                if (!factionTags.Contains(faction.Tag)) factionTags.Add(faction.Tag);
                foreach (long member in faction.Members.Keys) factionMembers.Add(member);
            }

            entry["ownerFactions"] = factionTags;
            entry["protectedIdentities"] = owners.Count + factionMembers.Count;
            double nearest = double.MaxValue;
            foreach (IMyPlayer player in OnlinePlayers())
            {
                if (owners.Contains(player.IdentityId)) return "owner-online";
                if (factionMembers.Contains(player.IdentityId)) return "faction-member-online";
                if (player.Character == null) continue;
                Vector3D position = player.GetPosition();
                foreach (IMyCubeGrid grid in group) nearest = Math.Min(nearest, Vector3D.Distance(position, grid.WorldMatrix.Translation));
            }

            entry["nearestPlayerM"] = nearest == double.MaxValue ? (object)null : nearest;
            entry["onlinePlayers"] = OnlinePlayers().Count;
            if (minDistance > 0 && nearest < minDistance) return "player-in-range";
            return null;
        }

        private static List<string> Strings(Dictionary<string, object> data, string key)
        {
            var list = new List<string>();
            object value;
            if (!data.TryGetValue(key, out value) || value == null) return list;
            var array = value as object[];
            if (array == null)
            {
                var arrayList = value as ArrayList;
                if (arrayList != null) array = arrayList.ToArray();
            }

            if (array != null) foreach (object item in array) list.Add(Convert.ToString(item, CultureInfo.InvariantCulture));
            return list;
        }
    }
}

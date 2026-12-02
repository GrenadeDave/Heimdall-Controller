using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using Heimdall.Native.Shared;
using Heimdall.Native.Shared.Engine;
using Sandbox.Definitions;
using Sandbox.ModAPI;
using VRage;
using VRage.Game;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRage.ObjectBuilders;
using VRageMath;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// Runs the boot's commands as a coroutine on the game thread. "yield return
    /// null" waits one frame; everything between two yields runs inside one
    /// Update(), so its Stopwatch time is game-thread time.
    ///
    /// Refusal codes follow the F21 restore preflight (cleanup_archive.rs):
    /// archive-missing, archive-unverified, archive-corrupt, original-exists,
    /// missing-definition, placement-occupied, restore-interrupted; plus
    /// copy-exists (a restored copy is already live) and already-restored
    /// (idempotent success for a repeated request).
    /// </summary>
    internal sealed partial class BackupRunner
    {
        private const int LinkWaitFrames = 900;
        private const int CloseWaitFrames = 600;

        private readonly string _root;
        private readonly List<Dictionary<string, object>> _commands;
        private readonly List<Dictionary<string, object>> _results;
        private readonly Action<string, string[]> _log;
        private readonly FrameMeter _meter;

        public BackupRunner(string root, List<Dictionary<string, object>> commands, List<Dictionary<string, object>> results, Action<string, string[]> log, FrameMeter meter)
        {
            _root = root;
            _commands = commands;
            _results = results;
            _log = log;
            _meter = meter;
        }

        public IEnumerator Run()
        {
            foreach (Dictionary<string, object> command in _commands)
            {
                string op = Vault.Str(command, "op") ?? "?";
                var result = new Dictionary<string, object>();
                result["op"] = op;
                result["frameStart"] = Frame();
                result["startedUnixMs"] = NowMs();
                // Slow-frame attribution: a blocking collection pauses the game thread too.
                int gc0 = GC.CollectionCount(0), gc1 = GC.CollectionCount(1), gc2 = GC.CollectionCount(2);
                _results.Add(result);
                _log("op-start", new[] { "op", op });
                _meter.Begin();

                IEnumerator step;
                switch (op)
                {
                    case "census": step = Census(command, result); break;
                    case "capture": step = Capture(command, result); break;
                    case "capture-all": step = CaptureAllOp(command, result); break;
                    case "verify-archive": step = VerifyArchiveOp(command, result); break;
                    case "codec-bench": step = CodecBench(command, result); break;
                    case "remove": step = Remove(command, result); break;
                    case "remove-restored": step = RemoveRestored(command, result); break;
                    case "save": step = Save(command, result); break;
                    case "restore": step = Restore(command, result); break;
                    case "grind-block": step = GrindBlock(command, result); break;
                    case "verify-world": step = VerifyWorld(command, result); break;
                    case "wait": step = Wait(command, result); break;
                    case "observe": step = Observe(command, result); break;
                    case "await-file": step = AwaitFile(command, result); break;
                    case "cleanup": step = Cleanup(command, result); break;
                    case "gc": step = Collect(result); break;
                    case "schedule-tick": step = ScheduleTick(command, result); break;
                    case "plan": step = PlanOp(command, result); break;
                    case "invoke-handler": step = InvokeHandler(command, result); break;
                    case "install-schedules": step = InstallSchedules(command, result); break;
                    case "anchor": step = Anchor(command, result); break;
                    case "voxels": step = Voxels(result); break;
                    case "terrain-preview": step = TerrainPreview(command, result); break;
                    case "terrain-apply": step = TerrainApply(command, result); break;
                    case "terrain-lab-setup": step = TerrainLabSetup(command, result); break;
                    case "voxel-content": step = VoxelContent(command, result); break;
                    case "refresh-configure": step = RefreshConfigure(command, result); break;
                    case "refresh-status": step = RefreshStatus(command, result); break;
                    case "refresh-catalog": step = RefreshCatalog(command, result); break;
                    case "refresh-sweep": step = RefreshSweep(command, result); break;
                    case "refresh-log": step = RefreshLog(command, result); break;
                    case "refresh-resolver-check": step = RefreshResolverCheck(command, result); break;
                    case "refresh-lab-mod": step = RefreshLabMod(command, result); break;
                    case "refresh-lab-undo": step = RefreshLabUndo(result); break;
                    case "refresh-lab-close": step = RefreshLabClose(command, result); break;
                    case "refresh-lab-swap": step = RefreshLabSwap(command, result); break;
                    case "lineage-fix": step = LineageFix(command, result); break;
                    case "lineage-grind": step = LineageGrind(command, result); break;
                    case "lineage-status": step = LineageStatus(command, result); break;
                    case "owner-grind": step = OwnerGrind(command, result); break;
                    case "npc-destroy": step = NpcDestroy(command, result); break;
                    case "owner-merge": step = OwnerMerge(command, result); break;
                    case "owner-removal-status": step = OwnerRemovalStatus(command, result); break;
                    case "capture-from": step = CaptureFrom(command, result); break;
                    case "refresh-spawn-copy": step = RefreshSpawnCopy(command, result); break;
                    case "refresh-inspect": step = RefreshInspect(command, result); break;
                    case "await-player": step = AwaitPlayer(command, result); break;
                    case "say": step = SayOp(command, result); break;
                    case "set-owner": step = SetOwner(command, result); break;
                    case "join-faction": step = JoinFaction(command, result); break;
                    case "await-occupied": step = AwaitOccupied(command, result); break;
                    case "economy-setup": step = EconomySetup(command, result); break;
                    case "grid-lab": step = GridLab(command, result); break;
                    default: result["outcome"] = "error"; result["error"] = "unknown-op"; step = null; break;
                }

                if (step != null)
                {
                    while (true)
                    {
                        bool more;
                        try
                        {
                            more = step.MoveNext();
                        }
                        catch (Exception error)
                        {
                            result["outcome"] = "error";
                            result["error"] = BackupPlugin.Describe(error);
                            result["stack"] = error.ToString();
                            break;
                        }

                        if (!more) break;
                        yield return null;
                    }
                }

                result["frameEnd"] = Frame();
                _log("op-done", new[] { "op", op, "outcome", Vault.Str(result, "outcome") ?? "?" });

                // The frame that ran the op's last slice is measured at the next Update.
                yield return null;
                result["frameStats"] = _meter.End();
                result["gcCollections"] = new Dictionary<string, object>
                {
                    { "gen0", GC.CollectionCount(0) - gc0 }, { "gen1", GC.CollectionCount(1) - gc1 }, { "gen2", GC.CollectionCount(2) - gc2 },
                    { "serverGc", System.Runtime.GCSettings.IsServerGC }, { "latencyMode", System.Runtime.GCSettings.LatencyMode.ToString() },
                };
            }
        }

        // ------------------------------------------------------------------
        // census / verify-world
        // ------------------------------------------------------------------

        private IEnumerator Census(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            var watch = Stopwatch.StartNew();
            var groups = new List<object>();
            GridLinkTypeEnum link = Link(Vault.Str(command, "linkType"));
            result["linkType"] = link.ToString();
            foreach (List<IMyCubeGrid> group in Groups(link))
            {
                GridGroupShape shape = EngineGridReader.FromLive(group, EngineGridReader.SteamOwner);
                GridFingerprint.StructureResult structure = GridFingerprint.Structure(shape);
                var members = new List<object>();
                foreach (IMyCubeGrid grid in group)
                {
                    members.Add(new Dictionary<string, object>
                    {
                        { "entityId", Id(grid.EntityId) },
                        { "name", grid.DisplayName },
                        { "blocks", BlockCount(grid) },
                        { "static", grid.IsStatic },
                    });
                }

                groups.Add(new Dictionary<string, object>
                {
                    { "rootEntityId", Id(group[0].EntityId) },
                    { "members", members },
                    { "blocks", structure.Blocks },
                    { "structure", structure.Digest },
                    { "occupied", Occupied(group) },
                });
            }

            result["groups"] = groups;
            result["players"] = PlayerCount();
            result["gameThreadMs"] = watch.Elapsed.TotalMilliseconds;
            result["outcome"] = "ok";
            yield break;
        }

        private IEnumerator VerifyWorld(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            string archiveId = Vault.Str(command, "archiveId");
            Dictionary<string, object> manifest = Vault.ReadJson(Vault.ManifestPath(_root, archiveId));
            if (manifest == null) { result["outcome"] = "error"; result["error"] = "archive-missing"; yield break; }
            var watch = Stopwatch.StartNew();
            string digest = Vault.Str(manifest, "structureDigest");

            var originalPresent = new List<object>();
            foreach (long id in SourceIds(manifest)) if (Exists(id)) originalPresent.Add(Id(id));

            var copies = new List<object>();
            foreach (List<IMyCubeGrid> group in Groups(Link(Vault.Str(manifest, "linkType"))))
            {
                GridGroupShape shape = EngineGridReader.FromLive(group, EngineGridReader.SteamOwner);
                GridFingerprint.StructureResult structure = GridFingerprint.Structure(shape);
                if (structure.Digest != digest) continue;
                var ids = new List<object>();
                foreach (IMyCubeGrid grid in group) ids.Add(Id(grid.EntityId));
                copies.Add(new Dictionary<string, object> { { "entityIds", ids }, { "owner", MajorityOwner(shape) }, { "blocks", structure.Blocks } });
            }

            result["archiveId"] = archiveId;
            result["structureDigest"] = digest;
            result["originalEntitiesPresent"] = originalPresent;
            result["matchingGroups"] = copies;
            result["matchingGroupCount"] = copies.Count;
            result["gridCount"] = AllGrids().Count;
            result["placement"] = PlacementCheck(manifest, Vector3D.Zero);
            result["gameThreadMs"] = watch.Elapsed.TotalMilliseconds;
            result["outcome"] = "ok";
        }

        private IEnumerator Wait(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            int frames;
            int.TryParse(Vault.Str(command, "frames") ?? "60", out frames);
            for (int i = 0; i < frames; i++) yield return null;
            result["outcome"] = "ok";
        }

        // ------------------------------------------------------------------
        // capture
        // ------------------------------------------------------------------

        private IEnumerator Capture(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            string archiveId = Vault.Str(command, "archiveId");
            long rootId = Convert.ToInt64(Vault.Str(command, "entityId"), CultureInfo.InvariantCulture);
            result["archiveId"] = archiveId;
            result["selectedEntityId"] = Id(rootId);
            string dir = Vault.ArchiveDir(_root, archiveId);
            if (Directory.Exists(dir))
            {
                Refuse(result, "archive-exists", "an archive with this id already exists");
                result["existingVerified"] = Vault.Bool(Vault.ReadJson(Path.Combine(dir, "manifest.json")), "verified");
                yield break;
            }

            var total = Stopwatch.StartNew();
            var watch = Stopwatch.StartNew();
            GridLinkTypeEnum link = Link(Vault.Str(command, "linkType"));
            result["linkType"] = link.ToString();
            List<IMyCubeGrid> group = Group(rootId, link);
            if (group == null) { Refuse(result, "grid-not-found", "no live grid with the selected entity id"); yield break; }
            if (Occupied(group)) { Refuse(result, "occupied", "a member grid has a seated pilot"); yield break; }
            // L2-33 (CONCEALMENT.md section 5.2): a concealed grid is captured as it is, with no
            // reveal (its builder doesn't depend on physics or updates). Reported for the lab's
            // concealed/revealed compare; absent when concealment isn't loaded.
            ConcealLink conceal = ConcealLink.Current;
            if (conceal.Present)
            {
                int concealedMembers = 0;
                foreach (IMyCubeGrid grid in group) if (conceal.IsConcealed(grid.EntityId)) concealedMembers++;
                result["concealedMembers"] = concealedMembers;
            }

            double resolveMs = watch.Elapsed.TotalMilliseconds;

            // Game-thread capture: engine builders plus the live view.
            watch.Restart();
            var builders = new List<MyObjectBuilder_CubeGrid>(group.Count);
            foreach (IMyCubeGrid grid in group) builders.Add((MyObjectBuilder_CubeGrid)grid.GetObjectBuilder(false));
            double builderMs = watch.Elapsed.TotalMilliseconds;

            watch.Restart();
            GridGroupShape live = EngineGridReader.FromLive(group, EngineGridReader.SteamOwner);
            double liveReadMs = watch.Elapsed.TotalMilliseconds;

            watch.Restart();
            GridGroupShape fromBuilders = EngineGridReader.FromBuilders(builders, EngineGridReader.SteamOwner);
            string groupLogical = GridFingerprint.MintLogicalId();
            live.LogicalGroupId = groupLogical;
            fromBuilders.LogicalGroupId = groupLogical;
            var logicalByEntity = new Dictionary<long, string>();
            foreach (GridShape grid in live.Grids)
            {
                grid.LogicalGridId = GridFingerprint.MintLogicalId();
                logicalByEntity[grid.EntityId] = grid.LogicalGridId;
            }

            foreach (GridShape grid in fromBuilders.Grids) grid.LogicalGridId = logicalByEntity[grid.EntityId];
            GridFingerprint.StructureResult liveStructure = GridFingerprint.Structure(live);
            GridFingerprint.StructureResult builderStructure = GridFingerprint.Structure(fromBuilders);
            string identity = GridFingerprint.Identity(live);
            double fingerprintMs = watch.Elapsed.TotalMilliseconds;

            watch.Restart();
            result["parity"] = Parity.Compare(group, builders, live, fromBuilders, liveStructure, builderStructure);
            double parityMs = watch.Elapsed.TotalMilliseconds;

            // Payload: one blueprint holding every member, as ALE GridBackup stores it.
            watch.Restart();
            var definitions = MyObjectBuilderSerializer.CreateNewObject<MyObjectBuilder_Definitions>();
            var blueprint = MyObjectBuilderSerializer.CreateNewObject<MyObjectBuilder_ShipBlueprintDefinition>();
            blueprint.Id = new SerializableDefinitionId(new MyObjectBuilderType(typeof(MyObjectBuilder_ShipBlueprintDefinition)), archiveId);
            blueprint.DisplayName = group[0].DisplayName;
            blueprint.CubeGrids = builders.ToArray();
            definitions.ShipBlueprints = new[] { blueprint };
            Directory.CreateDirectory(dir);
            string payload = Vault.PayloadPath(_root, archiveId);
            string serializer = Vault.Str(command, "serializer") ?? "memory";
            string codecName = Vault.Str(command, "payloadCodec") ?? DefaultPayloadCodec;
            result["serializer"] = serializer;
            PayloadWrite written;
            double serializeGameThreadMs;
            var away = new Stopwatch();
            int serializeFrames = 0;
            if (serializer == "file")
            {
                // Lab A/B only: the pre-slice-G path (temporary file, game thread, uncompressed).
                written = WritePayloadViaFile(payload, definitions);
                serializeGameThreadMs = watch.Elapsed.TotalMilliseconds;
            }
            else
            {
                // The builders are ours now (GetObjectBuilder copies), so serialization,
                // encoding, hashing and the atomic write run on a worker, as Keen's own
                // async save serializes off the game thread.
                byte codec;
                System.IO.Compression.CompressionLevel level;
                if (!PayloadCodec.TryParse(codecName, out codec, out level)) { Refuse(result, "unsupported-codec", codecName); yield break; }
                System.Threading.Tasks.Task<PayloadWrite> task = System.Threading.Tasks.Task.Run(delegate { return WritePayloadInMemory(payload, definitions, codec, level); });
                serializeGameThreadMs = watch.Elapsed.TotalMilliseconds;
                while (!task.IsCompleted)
                {
                    serializeFrames++;
                    away.Start();
                    yield return null;
                    away.Stop();
                }

                if (task.IsFaulted)
                {
                    Exception error = task.Exception.GetBaseException();
                    Refuse(result, "serialize-failed", error.GetType().Name + ": " + error.Message);
                    yield break;
                }

                written = task.Result;
            }

            if (written.Error != null) { Refuse(result, "serialize-failed", written.Error); yield break; }
            watch.Restart();
            string payloadSha = written.StoredSha256;
            long payloadBytes = written.StoredBytes;
            double serializeMs = written.SerializeMs + written.EncodeMs + written.WriteMs;
            double hashMs = written.HashMs;

            List<Dictionary<string, object>> required = RequiredDefinitions(builders);
            var members = new List<object>();
            foreach (IMyCubeGrid grid in group)
            {
                Vector3D position = grid.WorldMatrix.Translation;
                members.Add(new Dictionary<string, object>
                {
                    { "logicalGridId", logicalByEntity[grid.EntityId] },
                    { "sourceEntityId", Id(grid.EntityId) },
                    { "name", grid.DisplayName },
                    { "gridSize", grid.GridSizeEnum.ToString() },
                    { "static", grid.IsStatic },
                    { "blocks", BlockCount(grid) },
                    // L2-20 (N1): what the grid is worth in integrity, for the owner-removal rule.
                    { RestoreGuard.MemberIntegrityField, Math.Round(MaxIntegrity(grid), 1) },
                    { "position", new object[] { position.X, position.Y, position.Z } },
                    { "radiusM", Radius(grid) },
                    { "voxelPointsInside", VoxelPointsInside(builders.Find(b => b.EntityId == grid.EntityId), Vector3D.Zero) },
                });
            }

            var manifest = new Dictionary<string, object>
            {
                { "schema", Vault.ManifestSchema },
                { "archiveId", archiveId },
                { "createdUnixMs", NowMs() },
                { "world", WorldInfo() },
                { "logicalGroupId", groupLogical },
                { "rootSourceEntityId", Id(rootId) },
                { "members", members },
                { "gridCount", group.Count },
                { "blockCount", liveStructure.Blocks },
                { "owner", MajorityOwner(live) },
                { "fingerprintVersion", GridFingerprint.Version },
                { "identityScheme", GridFingerprint.IdentityScheme },
                { "identityDigest", identity },
                { "structureScheme", GridFingerprint.StructureScheme },
                { "structureDigest", liveStructure.Digest },
                { "payloadScheme", GridFingerprint.PayloadScheme },
                { "payloadFile", "payload.sbcPB" },
                { "payloadFormat", written.Codec == "legacy" ? "MyObjectBuilder_Definitions/ShipBlueprints, protobuf, uncompressed" : "MyObjectBuilder_Definitions/ShipBlueprints, protobuf, " + PayloadCodec.Scheme },
                { "payloadCodec", written.Codec },
                { "payloadSha256", payloadSha },
                { "payloadBytes", payloadBytes },
                { "payloadDecodedBytes", written.DecodedBytes },
                { "payloadDecodedSha256", written.DecodedSha256 },
                { "requiredDefinitions", required },
                { "linkType", link.ToString() },
                { "voxelSampling", VoxelSampling },
                { "subjectId", SubjectId(group) },
                // L2-18: a Fix ship capture (reason panel-fix) is staff-only even if its lineage write fails.
                { "captureReason", Vault.Str(command, "reason") ?? "capture" },
                // L2-19 (R1): the owner-grind tally now; only grinding after this archive counts against it.
                { RestoreGuard.BaselineField, OwnerRemoval.Baseline(group.ConvertAll(delegate (IMyCubeGrid g) { return g.EntityId; })) },
                { RestoreGuard.BaselineHpField, OwnerRemoval.BaselineHp(group.ConvertAll(delegate (IMyCubeGrid g) { return g.EntityId; })) },
                { "cleanupRunId", Vault.Str(command, "cleanupRunId") },
                { "scheduleId", Vault.Str(command, "scheduleId") },
                { "slotUnixMs", command.ContainsKey("slotUnixMs") ? command["slotUnixMs"] : null },
                { "verified", false },
            };
            // L2-25: a whole-server archive carries what started it and its run.
            if (Vault.Str(command, "trigger") != null) manifest["trigger"] = Vault.Str(command, "trigger");
            if (Vault.Str(command, "runId") != null) manifest["runId"] = Vault.Str(command, "runId");
            Vault.WriteAtomic(Vault.ManifestPath(_root, archiveId), BackupPlugin.Json(manifest));
            double gameThreadMs = total.Elapsed.TotalMilliseconds - away.Elapsed.TotalMilliseconds;

            // Verify from disk before the archive may authorize anything.
            yield return null;
            Dictionary<string, object> verification = VerifyCore(manifest);
            bool verified = Vault.Bool(verification, "ok") && liveStructure.Digest == builderStructure.Digest;
            manifest["verified"] = verified;
            manifest["verifiedUnixMs"] = NowMs();
            Vault.WriteAtomic(Vault.ManifestPath(_root, archiveId), BackupPlugin.Json(manifest));
            // L2-16: the owner's own removal of these grids is now watched.
            OwnerRemoval.NoteArchive(manifest);

            result["manifest"] = manifest;
            result["verification"] = verification;
            result["liveStructure"] = liveStructure.Digest;
            result["builderStructure"] = builderStructure.Digest;
            result["liveEqualsBuilder"] = liveStructure.Digest == builderStructure.Digest;
            result["structureWarnings"] = liveStructure.Warnings;
            result["links"] = liveStructure.Links;
            result["externalLinks"] = liveStructure.ExternalLinks;
            result["items"] = liveStructure.Items;
            result["timings"] = new Dictionary<string, object>
            {
                { "resolveGroupMs", resolveMs },
                { "getObjectBuilderMs", builderMs },
                { "liveReadMs", liveReadMs },
                { "fingerprintMs", fingerprintMs },
                { "parityMs", parityMs },
                { "serializeWriteMs", serializeMs },
                { "payloadHashMs", hashMs },
                { "serializer", serializer },
                { "serializeGameThreadMs", serializeGameThreadMs },
                { "serializeFrames", serializeFrames },
                { "serializeOnGameThread", written.OnGameThread },
                { "protobufSerializeMs", written.SerializeMs },
                { "encodeMs", written.EncodeMs },
                { "writeMs", written.WriteMs },
                { "captureGameThreadMs", builderMs + liveReadMs + resolveMs },
                { "captureTotalGameThreadMs", gameThreadMs },
                { "captureWallMs", total.Elapsed.TotalMilliseconds },
                { "verifyMs", verification["elapsedMs"] },
            };
            result["outcome"] = verified ? "captured" : "captured-unverified";
            if (verified)
            {
                // SDK event (PLUGIN-ECOSYSTEM.md 4.3): only for a verified archive.
                var entityIds = new List<long>();
                foreach (Dictionary<string, object> member in Vault.List(manifest, "members"))
                {
                    entityIds.Add(Convert.ToInt64(Vault.Str(member, "sourceEntityId"), CultureInfo.InvariantCulture));
                }

                result["event"] = SdkEvents.Publish("backup.archived",
                    "archiveId", archiveId,
                    "reason", Vault.Str(command, "reason") ?? "capture",
                    "entityIds", entityIds.ToArray());
            }
        }

        // ------------------------------------------------------------------
        // verify-archive
        // ------------------------------------------------------------------

        private IEnumerator VerifyArchiveOp(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            string archiveId = Vault.Str(command, "archiveId");
            result["archiveId"] = archiveId;
            Dictionary<string, object> manifest = Vault.ReadJson(Vault.ManifestPath(_root, archiveId));
            if (manifest == null) { Refuse(result, "archive-missing", "no manifest"); yield break; }
            Dictionary<string, object> verification = VerifyCore(manifest);
            result["verification"] = verification;
            result["manifestVerified"] = Vault.Bool(manifest, "verified");
            result["outcome"] = Vault.Bool(verification, "ok") && Vault.Bool(manifest, "verified") ? "verified" : "refused";
            if (!Vault.Bool(verification, "ok")) result["reason"] = verification["reason"];
        }

        /// <summary>
        /// Lab measurement: the size and time trade-off of each codec on one archive's real
        /// payload, all on a worker (best of N per codec, so a cold JIT does not count).
        /// </summary>
        private IEnumerator CodecBench(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            string archiveId = Vault.Str(command, "archiveId");
            result["archiveId"] = archiveId;
            string path = Vault.PayloadPath(_root, archiveId);
            if (!File.Exists(path)) { Refuse(result, "archive-missing", "no payload"); yield break; }
            int rounds = command.ContainsKey("rounds") ? Convert.ToInt32(command["rounds"], CultureInfo.InvariantCulture) : 5;
            var rows = new List<object>();
            long decodedBytes = 0;
            string storedCodec = null;
            System.Threading.Tasks.Task task = System.Threading.Tasks.Task.Run(delegate
            {
                PayloadCodec.Decoded stored = PayloadCodec.Decode(File.ReadAllBytes(path));
                storedCodec = stored.Codec;
                byte[] raw = stored.Bytes;
                decodedBytes = raw.Length;
                foreach (string codec in new[] { "none", "deflate-fastest", "deflate-optimal" })
                {
                    byte[] encoded = null;
                    double encodeMs = double.MaxValue, decodeMs = double.MaxValue, hashMs = double.MaxValue;
                    for (int round = 0; round < rounds; round++)
                    {
                        var watch = Stopwatch.StartNew();
                        encoded = PayloadCodec.Encode(raw, codec);
                        encodeMs = Math.Min(encodeMs, watch.Elapsed.TotalMilliseconds);
                        watch.Restart();
                        PayloadCodec.Decode(encoded);
                        decodeMs = Math.Min(decodeMs, watch.Elapsed.TotalMilliseconds);
                        watch.Restart();
                        GridFingerprint.Payload(encoded);
                        hashMs = Math.Min(hashMs, watch.Elapsed.TotalMilliseconds);
                    }

                    rows.Add(new Dictionary<string, object>
                    {
                        { "codec", codec }, { "storedBytes", encoded.Length }, { "ratio", (double)encoded.Length / Math.Max(1, raw.Length) },
                        { "encodeMs", encodeMs }, { "decodeMs", decodeMs }, { "storedHashMs", hashMs },
                    });
                }
            });
            int frames = 0;
            while (!task.IsCompleted) { frames++; yield return null; }
            if (task.IsFaulted) { Refuse(result, "bench-failed", task.Exception.GetBaseException().Message); yield break; }
            Dictionary<string, object> manifest = Vault.ReadJson(Vault.ManifestPath(_root, archiveId));
            result["blocks"] = manifest == null ? null : manifest["blockCount"];
            result["grids"] = manifest == null ? null : manifest["gridCount"];
            result["storedCodec"] = storedCodec;
            result["decodedBytes"] = decodedBytes;
            result["rounds"] = rounds;
            result["rows"] = rows;
            result["frames"] = frames;
            result["outcome"] = "measured";
        }

        /// <summary>Payload bytes, decodability, structure and loaded definitions, all from disk.</summary>
        private Dictionary<string, object> VerifyCore(Dictionary<string, object> manifest)
        {
            var watch = Stopwatch.StartNew();
            var result = new Dictionary<string, object>();
            string archiveId = Vault.Str(manifest, "archiveId");
            string payload = Vault.PayloadPath(_root, archiveId);
            result["ok"] = false;
            if (!File.Exists(payload)) { result["reason"] = "archive-missing"; result["elapsedMs"] = watch.Elapsed.TotalMilliseconds; return result; }

            byte[] stored = File.ReadAllBytes(payload);
            string sha = GridFingerprint.Payload(stored);
            result["payloadSha256"] = sha;
            result["payloadIntact"] = sha == Vault.Str(manifest, "payloadSha256");
            double hashMs = watch.Elapsed.TotalMilliseconds;
            if (!(bool)result["payloadIntact"]) { result["reason"] = "archive-corrupt"; result["elapsedMs"] = watch.Elapsed.TotalMilliseconds; return result; }

            string codec, problem;
            List<MyObjectBuilder_CubeGrid> builders = DecodePayload(stored, out codec, out problem);
            double decodeMs = watch.Elapsed.TotalMilliseconds - hashMs;
            result["payloadCodec"] = codec;
            if (builders == null) { result["reason"] = "archive-corrupt"; result["detail"] = "payload does not decode (" + problem + ")"; result["elapsedMs"] = watch.Elapsed.TotalMilliseconds; return result; }
            string expectedCodec = Vault.Str(manifest, "payloadCodec");
            if (expectedCodec != null && expectedCodec != codec) { result["reason"] = "archive-corrupt"; result["detail"] = "payload codec " + codec + " but manifest says " + expectedCodec; result["elapsedMs"] = watch.Elapsed.TotalMilliseconds; return result; }

            GridFingerprint.StructureResult structure = GridFingerprint.Structure(EngineGridReader.FromBuilders(builders, EngineGridReader.SteamOwner));
            result["structureDigest"] = structure.Digest;
            result["structureMatches"] = structure.Digest == Vault.Str(manifest, "structureDigest");
            result["grids"] = structure.Grids;
            result["blocks"] = structure.Blocks;

            var missing = new List<object>();
            foreach (Dictionary<string, object> definition in Vault.List(manifest, "requiredDefinitions"))
            {
                if (!DefinitionLoaded(Vault.Str(definition, "id"))) missing.Add(definition);
            }

            result["missingDefinitions"] = missing;
            result["hashMs"] = hashMs;
            result["decodeMs"] = decodeMs;
            result["elapsedMs"] = watch.Elapsed.TotalMilliseconds;
            if (!(bool)result["structureMatches"]) { result["reason"] = "archive-corrupt"; result["detail"] = "decoded structure differs from manifest"; return result; }
            if (missing.Count > 0) { result["reason"] = "missing-definition"; return result; }
            result["ok"] = true;
            return result;
        }

        // ------------------------------------------------------------------
        // remove
        // ------------------------------------------------------------------

        private IEnumerator Remove(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            string archiveId = Vault.Str(command, "archiveId");
            result["archiveId"] = archiveId;
            Dictionary<string, object> manifest = Vault.ReadJson(Vault.ManifestPath(_root, archiveId));
            if (manifest == null) { Refuse(result, "archive-missing", "no manifest"); yield break; }
            if (!Vault.Bool(manifest, "verified")) { Refuse(result, "archive-unverified", "archive was never verified"); yield break; }

            // Archive first: re-verify the bytes on disk immediately before removal.
            Dictionary<string, object> verification = VerifyCore(manifest);
            result["verification"] = verification;
            if (!Vault.Bool(verification, "ok")) { Refuse(result, Vault.Str(verification, "reason"), "archive failed verification"); yield break; }

            var watch = Stopwatch.StartNew();
            long rootId = Convert.ToInt64(Vault.Str(manifest, "rootSourceEntityId"), CultureInfo.InvariantCulture);
            List<IMyCubeGrid> group = Group(rootId, Link(Vault.Str(manifest, "linkType")));
            if (group == null) { Refuse(result, "original-missing", "the archived original is not in the world"); yield break; }

            var expected = new HashSet<long>(SourceIds(manifest));
            var actual = new HashSet<long>();
            foreach (IMyCubeGrid grid in group) actual.Add(grid.EntityId);
            if (!expected.SetEquals(actual)) { Refuse(result, "group-members-changed", "live group membership differs from the archive"); yield break; }
            if (Occupied(group)) { Refuse(result, "occupied", "a member grid has a seated pilot"); yield break; }

            GridFingerprint.StructureResult structure = GridFingerprint.Structure(EngineGridReader.FromLive(group, EngineGridReader.SteamOwner));
            if (structure.Digest != Vault.Str(manifest, "structureDigest"))
            {
                Refuse(result, "group-manifest-changed", "the live group changed since capture");
                result["liveStructure"] = structure.Digest;
                yield break;
            }

            double revalidateMs = watch.Elapsed.TotalMilliseconds;
            watch.Restart();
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
            Vault.WriteAtomic(Path.Combine(Vault.ArchiveDir(_root, archiveId), "removal.json"), BackupPlugin.Json(new Dictionary<string, object>
            {
                { "archiveId", archiveId },
                { "removedUnixMs", NowMs() },
                { "entityIds", IdList(expected) },
                { "remaining", remaining },
            }));
            result["removedEntityIds"] = IdList(expected);
            Expect(expected, false, "remove " + archiveId);
            result["remaining"] = remaining;
            result["timings"] = new Dictionary<string, object>
            {
                { "verifyMs", verification["elapsedMs"] },
                { "revalidateGameThreadMs", revalidateMs },
                { "closeGameThreadMs", closeMs },
                { "framesUntilGone", frames },
            };
            result["outcome"] = remaining.Count == 0 ? "removed" : "remove-incomplete";
        }

        // ------------------------------------------------------------------
        // save
        // ------------------------------------------------------------------

        /// <summary>
        /// "async" (default): Keen's autosave path, MyAsyncSaving. The world snapshot is
        /// taken on the game thread; the files (including Keen's slow "checking file
        /// access" pass) are written on a worker, and the callback fires when done.
        /// "sync": IMySession.Save, which does all of it on the game thread.
        /// </summary>
        private IEnumerator Save(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            string strategy = Vault.Str(command, "strategy") ?? "async";
            result["strategy"] = strategy;
            var watch = Stopwatch.StartNew();
            DateTime began = DateTime.UtcNow;
            if (strategy == "sync")
            {
                bool saved = MyAPIGateway.Session.Save(null);
                result["saveGameThreadMs"] = watch.Elapsed.TotalMilliseconds;
                if (!saved)
                {
                    result["saved"] = false;
                    result["outcome"] = "save-failed";
                    yield break;
                }

                IEnumerator syncProof = ProveDurable(began, result);
                while (syncProof.MoveNext()) yield return null;
                yield break;
            }

            // One save at a time: wait out any save already writing.
            int queued = 0;
            while (Sandbox.Game.Screens.Helpers.MyAsyncSaving.InProgress && queued < 7200)
            {
                queued++;
                yield return null;
            }

            result["framesQueuedBehindOtherSave"] = queued;
            watch.Restart();
            began = DateTime.UtcNow;
            bool snapshotDone = false;
            Sandbox.Game.Screens.Helpers.MyAsyncSaving.Start(delegate { snapshotDone = true; }, null);
            result["startGameThreadMs"] = watch.Elapsed.TotalMilliseconds;

            // The callback fires when the snapshot is taken; the files are written by a
            // worker afterwards, and InProgress stays true until that worker is done.
            int frames = 0;
            while ((!snapshotDone || Sandbox.Game.Screens.Helpers.MyAsyncSaving.InProgress) && frames < 7200)
            {
                frames++;
                if (snapshotDone && !result.ContainsKey("snapshotWallMs")) result["snapshotWallMs"] = watch.Elapsed.TotalMilliseconds;
                yield return null;
            }

            bool finished = snapshotDone && !Sandbox.Game.Screens.Helpers.MyAsyncSaving.InProgress;
            result["saveWallMs"] = watch.Elapsed.TotalMilliseconds;
            result["framesUntilEngineIdle"] = frames;
            if (!finished)
            {
                result["saved"] = false;
                result["outcome"] = "save-timeout";
                yield break;
            }

            IEnumerator proof = ProveDurable(began, result);
            while (proof.MoveNext()) yield return null;
        }

        // ------------------------------------------------------------------
        // Save durability (L1-03: OnSaved and the async-save callback fire at the
        // snapshot, before the world reaches disk). A save op reports "saved" only
        // when SaveEvidence (L1's contract) says Durable for every expectation:
        // removed grids absent, restored grids present, in a complete sector file
        // rewritten after the save began, with the engine not saving.
        // ------------------------------------------------------------------

        private sealed class Expectation
        {
            public long EntityId;
            public bool Present;
            public string Source;
        }

        private readonly List<Expectation> _expectations = new List<Expectation>();

        private void Expect(IEnumerable<long> ids, bool present, string source)
        {
            // The latest expectation for an entity wins: a restore then its removal in one
            // session expects the save to show the grid absent, not both (run 1, G2).
            foreach (long id in ids)
            {
                long entity = id;
                _expectations.RemoveAll(delegate (Expectation e) { return e.EntityId == entity; });
                _expectations.Add(new Expectation { EntityId = id, Present = present, Source = source });
            }
        }

        private static readonly System.Reflection.FieldInfo SnapshotFlag =
            typeof(Sandbox.Game.World.MySession).GetField("m_isSnapshotSaveInProgress", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic);

        /// <summary>Null when the engine flag cannot be observed: then nothing is ever durable (fail closed).</summary>
        private static bool? EngineSaving()
        {
            if (SnapshotFlag == null || Sandbox.Game.World.MySession.Static == null) return null;
            return Sandbox.Game.Screens.Helpers.MyAsyncSaving.InProgress || (bool)SnapshotFlag.GetValue(Sandbox.Game.World.MySession.Static);
        }

        private IEnumerator ProveDurable(DateTime began, Dictionary<string, object> result)
        {
            var proofWatch = Stopwatch.StartNew();
            var pending = new List<Expectation>(_expectations);
            bool freshnessOnly = pending.Count == 0;
            if (freshnessOnly) pending.Add(new Expectation { EntityId = 0, Present = false, Source = "freshness-only" });
            string world = MyAPIGateway.Session.CurrentPath;
            System.Threading.Tasks.Task<List<object>> check = null;
            var results = new List<object>();
            int frames = 0, checks = 0, wait = 0;
            string verdict = "not-durable";
            bool sawEngineSaving = false;
            while (frames < 7200)
            {
                bool? saving = EngineSaving();
                if (saving == null) { verdict = "engine-flag-unavailable"; break; }
                if (saving.Value) sawEngineSaving = true;
                if (check == null && !saving.Value && wait <= 0)
                {
                    checks++;
                    List<Expectation> snapshot = pending;
                    check = System.Threading.Tasks.Task.Run(delegate
                    {
                        var rows = new List<object>();
                        foreach (Expectation expectation in snapshot)
                        {
                            string detail;
                            SaveDurability state = SaveEvidence.Check(
                                world, expectation.EntityId, expectation.Present, began, false, out detail);
                            rows.Add(new Dictionary<string, object>
                            {
                                { "entityId", Id(expectation.EntityId) }, { "expectPresent", expectation.Present },
                                { "source", expectation.Source }, { "state", state.ToString() }, { "detail", detail },
                            });
                        }

                        return rows;
                    });
                }

                if (check != null && check.IsCompleted)
                {
                    results = check.Result;
                    check = null;
                    bool all = true, contradicted = false;
                    foreach (Dictionary<string, object> row in results)
                    {
                        string state = (string)row["state"];
                        all &= state == "Durable";
                        contradicted |= state == "Contradicted";
                    }

                    if (contradicted) { verdict = "contradicted"; break; }
                    if (all) { verdict = "durable"; break; }
                    wait = 30;
                }

                wait--;
                frames++;
                yield return null;
            }

            result["durability"] = new Dictionary<string, object>
            {
                { "verdict", verdict }, { "contract", "SaveEvidence (Heimdall.Native.Shared.Engine, L1-04)" },
                { "expectations", pending.Count }, { "freshnessOnly", freshnessOnly }, { "checks", checks },
                { "framesWaited", frames }, { "waitMs", proofWatch.Elapsed.TotalMilliseconds },
                { "engineSavingSeenAfterCallback", sawEngineSaving }, { "evidence", results },
                { "saveBeganUtc", began.ToString("o", CultureInfo.InvariantCulture) },
            };
            bool durable = verdict == "durable";
            result["saved"] = durable;
            result["savedUnixMs"] = NowMs();
            result["outcome"] = durable ? "saved" : (verdict == "contradicted" ? "save-contradicted" : "save-not-durable");
            if (durable) _expectations.Clear();
        }

        // ------------------------------------------------------------------
        // restore
        // ------------------------------------------------------------------

        /// <summary>HEIMDALL_BACKUP_PLAYER_COOLDOWN_SECONDS (0 to 86400, default 600).</summary>
        private static readonly int PlayerCooldownSeconds = RestoreGuard.CooldownSeconds(Environment.GetEnvironmentVariable("HEIMDALL_BACKUP_PLAYER_COOLDOWN_SECONDS"));

        /// <summary>
        /// Lab only (the command file): grind one block off a restored copy, as a player
        /// with a grinder would in L5-07's sequence. The copy is named by archiveId and
        /// requestId, or archiveId and requestedBy "player:steam" (that player's journal).
        /// Takes the last armor block (no FatBlock) of the largest grid, else its last block.
        /// </summary>
        private IEnumerator GrindBlock(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            string archiveId = Vault.Str(command, "archiveId");
            string requestId = Vault.Str(command, "requestId");
            string steam = RestoreGuard.PlayerSteam(Vault.Str(command, "requestedBy"));
            if (requestId == null && steam != null && Vault.IsSafeId(archiveId)) requestId = RestoreGuard.PlayerRequestId(steam, archiveId);
            if (!Vault.IsSafeId(archiveId) || !Vault.IsSafeId(requestId)) { Refuse(result, "request-invalid", "needs archiveId and requestId or requestedBy"); yield break; }
            result["archiveId"] = archiveId;
            result["requestId"] = requestId;
            List<IMyCubeGrid> grids = PresentGrids(Vault.Longs(Vault.ReadJson(Vault.JournalPath(_root, archiveId, requestId)), "spawnedEntityIds"));
            IMyCubeGrid target = null;
            var blocks = new List<IMySlimBlock>();
            foreach (IMyCubeGrid grid in grids)
            {
                var these = new List<IMySlimBlock>();
                grid.GetBlocks(these, null);
                if (target == null || these.Count > blocks.Count) { target = grid; blocks = these; }
            }

            if (target == null || blocks.Count < 2) { Refuse(result, "no-copy", "no restored grid with two or more blocks"); yield break; }
            IMySlimBlock pick = blocks[blocks.Count - 1];
            for (int i = blocks.Count - 1; i >= 0; i--) if (blocks[i].FatBlock == null) { pick = blocks[i]; break; }
            result["gridEntityId"] = Id(target.EntityId);
            result["blocksBefore"] = blocks.Count;
            result["block"] = pick.BlockDefinition.Id.ToString();
            result["position"] = new object[] { pick.Position.X, pick.Position.Y, pick.Position.Z };
            target.RazeBlock(pick.Position);
            for (int i = 0; i < 30; i++) yield return null;
            var after = new List<IMySlimBlock>();
            if (Exists(target.EntityId)) target.GetBlocks(after, null);
            result["blocksAfter"] = after.Count;
            result["outcome"] = after.Count == blocks.Count - 1 ? "ground" : "grind-unexpected";
        }

        private IEnumerator Restore(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            string archiveId = Vault.Str(command, "archiveId");
            string requestId = Vault.Str(command, "requestId");
            result["archiveId"] = archiveId;
            result["requestId"] = requestId;
            string requestedBy = Vault.Str(command, "requestedBy");
            string manifestPath = Vault.ManifestPath(_root, archiveId);

            var preflight = Stopwatch.StartNew();
            Dictionary<string, object> manifest = Vault.ReadJson(manifestPath);
            if (manifest == null) { Refuse(result, "archive-missing", "no manifest"); yield break; }
            if (!Vault.Bool(manifest, "verified")) { Refuse(result, "archive-unverified", "archive was never verified"); yield break; }
            Dictionary<string, object> verification = VerifyCore(manifest);
            result["verification"] = verification;
            if (!Vault.Bool(verification, "ok"))
            {
                Refuse(result, Vault.Str(verification, "reason"), "archive failed verification");
                yield break;
            }

            // Preflight is spread over frames so it never stacks onto the spawn frame.
            double preflightGameThreadMs = preflight.Elapsed.TotalMilliseconds;
            double preflightWorstSliceMs = preflightGameThreadMs;
            yield return null;
            var slice = Stopwatch.StartNew();

            // The guard (L2-10, the L5-07 HIGH): player request id, a player's repeat,
            // lineage copies, one restore per archive, cooldown. See RestoreGuard.
            RestoreGuard.Decision guard = RestoreGuard.Preflight(_root, archiveId, requestId, requestedBy, Vault.Str(command, "limit"),
                Exists, delegate (string other) { return SplitPieces(archiveId, other); }, NowMs(), PlayerCooldownSeconds, SourceIds(manifest));
            foreach (KeyValuePair<string, object> field in guard.Fields) result[field.Key] = field.Value;
            requestId = guard.RequestId;
            result["requestId"] = requestId;
            bool limited = guard.Limited;
            if (guard.Outcome == "already-restored") { result["outcome"] = "already-restored"; yield break; }
            if (guard.Outcome == "refused") { Refuse(result, guard.Reason, guard.Detail); yield break; }
            string journalPath = Vault.JournalPath(_root, archiveId, requestId);

            string digest = Vault.Str(manifest, "structureDigest");
            int attempt = 1;
            Dictionary<string, object> journal = Vault.ReadJson(journalPath);
            if (journal != null)
            {
                string state = Vault.Str(journal, "state");
                List<long> spawned = Vault.Longs(journal, "spawnedEntityIds");
                result["priorState"] = state;
                if (state == "removed")
                {
                    Refuse(result, "request-closed", "this request's restore was removed; use a new request id");
                    yield break;
                }

                if (spawned.Count > 0)
                {
                    List<IMyCubeGrid> present = PresentGrids(spawned);
                    if (present.Count == spawned.Count)
                    {
                        GridFingerprint.StructureResult current = GridFingerprint.Structure(EngineGridReader.FromLive(present, EngineGridReader.SteamOwner));
                        result["existingEntityIds"] = IdList(spawned);
                        result["existingStructure"] = current.Digest;
                        result["preflightMs"] = preflight.Elapsed.TotalMilliseconds;
                        if (current.Digest == digest)
                        {
                            // Idempotent: the same request already produced this grid. No spawn.
                            result["outcome"] = "already-restored";
                            yield break;
                        }

                        Refuse(result, "restore-diverged", "the grid this request restored has changed since");
                        yield break;
                    }

                    // The spawn was recorded but is not in the world (an unsaved restore was
                    // lost). Fall through to the normal checks and spawn again.
                    attempt = Convert.ToInt32(Vault.Str(journal, "attempt") ?? "1", CultureInfo.InvariantCulture) + 1;
                    result["priorSpawnAbsent"] = true;
                }
                else
                {
                    Refuse(result, "restore-interrupted", "a previous attempt started and recorded no spawn; operator review required");
                    yield break;
                }
            }

            // Original check first (cheap), then the copy scan, one live group per frame.
            var present0 = new List<object>();
            OriginalPresent(manifest, present0, result);
            if (present0.Count > 0)
            {
                result["originalEntitiesPresent"] = present0;
                Refuse(result, "original-exists", "the archived original is still in the world");
                yield break;
            }

            GridLinkTypeEnum link = Link(Vault.Str(manifest, "linkType"));
            var roots = new List<long>();
            foreach (List<IMyCubeGrid> group in Groups(link)) roots.Add(group[0].EntityId);
            foreach (long rootId in roots)
            {
                slice.Restart();
                List<IMyCubeGrid> group = Group(rootId, link);
                if (group != null && GridFingerprint.Structure(EngineGridReader.FromLive(group, EngineGridReader.SteamOwner)).Digest == digest)
                {
                    var ids = new List<object>();
                    foreach (IMyCubeGrid grid in group) ids.Add(Id(grid.EntityId));
                    result["copyEntityIds"] = ids;
                    Refuse(result, "copy-exists", "a grid with the archived structure is already in the world");
                    yield break;
                }

                double spent = slice.Elapsed.TotalMilliseconds;
                preflightGameThreadMs += spent;
                if (spent > preflightWorstSliceMs) preflightWorstSliceMs = spent;
                yield return null;
            }

            // Placement: "original" (exact, refuse if occupied), "forced" (original if
            // clear, else the nearest clear spot around it), "near-position" and
            // "near-player" (the nearest clear spot around a point). Every candidate
            // goes through the same cell-overlap check; one candidate per frame.
            List<MyObjectBuilder_CubeGrid> archivedBuilders = ReadPayload(Vault.PayloadPath(_root, archiveId));
            if (archivedBuilders == null || archivedBuilders.Count == 0 || !archivedBuilders[0].PositionAndOrientation.HasValue)
            {
                Refuse(result, "archive-corrupt", "payload has no positioned grid");
                yield break;
            }

            string placementMode = Vault.Str(command, "placement") ?? "original";
            result["placementMode"] = placementMode;
            Vector3D origin = archivedBuilders[0].PositionAndOrientation.Value.Position;
            Vector3D target = origin;
            bool search = placementMode != "original";
            bool includeTarget = true;
            if (placementMode == "near-position")
            {
                object[] position = command.ContainsKey("position") ? command["position"] as object[] : null;
                if (position == null && command.ContainsKey("position") && command["position"] is ArrayList) position = ((ArrayList)command["position"]).ToArray();
                if (position == null || position.Length != 3) { Refuse(result, "placement-invalid", "near-position needs position [x,y,z]"); yield break; }
                target = new Vector3D(Convert.ToDouble(position[0], CultureInfo.InvariantCulture), Convert.ToDouble(position[1], CultureInfo.InvariantCulture), Convert.ToDouble(position[2], CultureInfo.InvariantCulture));
            }
            else if (placementMode == "near-player")
            {
                IMyPlayer player = Vault.Str(command, "player") == "current" ? _player : FindPlayer(Vault.Str(command, "player"));
                if (player == null || player.Character == null) { Refuse(result, "player-not-online", "near-player needs an online player with a character"); yield break; }
                target = player.GetPosition();
                includeTarget = false;
                result["playerIdentityId"] = Id(player.IdentityId);
            }
            else if (placementMode != "original" && placementMode != "forced")
            {
                Refuse(result, "placement-invalid", "unknown placement " + placementMode);
                yield break;
            }

            double step = 10;
            foreach (Dictionary<string, object> member in Vault.List(manifest, "members"))
            {
                step = Math.Max(step, 2 * Convert.ToDouble(member["radiusM"], CultureInfo.InvariantCulture) + 10);
            }

            Dictionary<string, object> placement = null;
            Dictionary<string, object> firstPlacement = null;
            Vector3D delta = Vector3D.Zero;
            int attempts = 0;
            foreach (Vector3D candidate in PlacementCandidates(target, step, includeTarget, search ? 5 : 0))
            {
                slice.Restart();
                attempts++;
                Vector3D trial = candidate - origin;
                Dictionary<string, object> check = PlacementCheck(manifest, trial);
                if (firstPlacement == null) firstPlacement = check;
                double spent = slice.Elapsed.TotalMilliseconds;
                preflightGameThreadMs += spent;
                if (spent > preflightWorstSliceMs) preflightWorstSliceMs = spent;
                if (Vault.Bool(check, "clear")) { placement = check; delta = trial; break; }
                if (!search) break;
                yield return null;
            }

            result["placementAttempts"] = attempts;
            result["placement"] = placement ?? firstPlacement;
            result["placementDelta"] = new object[] { delta.X, delta.Y, delta.Z };
            result["placementDistanceFromOriginalM"] = delta.Length();
            if (placement == null)
            {
                Refuse(result, placementMode == "original" ? "placement-occupied" : "no-clear-placement",
                    placementMode == "original" ? "the original position is occupied" : "no clear position found within the search");
                yield break;
            }

            // Optional pre-warm: load the archive's distinct block models on a worker
            // before the spawn, so the spawn frame does not pay first-use model loads.
            if (Vault.Bool(command, "prewarm"))
            {
                var models = new SortedSet<string>(StringComparer.OrdinalIgnoreCase);
                foreach (MyObjectBuilder_CubeGrid grid in archivedBuilders)
                {
                    if (grid.CubeBlocks == null) continue;
                    foreach (MyObjectBuilder_CubeBlock cube in grid.CubeBlocks)
                    {
                        MyCubeBlockDefinition definition;
                        if (!MyDefinitionManager.Static.TryGetCubeBlockDefinition(new MyDefinitionId(cube.TypeId, cube.SubtypeName), out definition) || definition == null) continue;
                        if (!string.IsNullOrEmpty(definition.Model)) models.Add(definition.Model);
                        // Construction-stage models only matter for blocks that are not finished.
                        if (definition.BuildProgressModels == null || cube.BuildPercent >= 1f) continue;
                        foreach (var progress in definition.BuildProgressModels) if (progress != null && !string.IsNullOrEmpty(progress.File)) models.Add(progress.File);
                    }
                }

                var modelList = new List<string>(models);
                int loaded = 0, failed = 0, workerThread = 0, missingShapes = 0;
                string firstError = null;
                // "parallel" (default): a Keen ParallelTasks worker. Those threads are
                // Havok-initialised, so MyModel.LoadData also builds the collision shapes.
                // "task" (the slice C path, lab A/B only): a plain thread-pool thread, where
                // LoadData marks the model loaded WITHOUT its Havok collision shapes.
                string prewarmThread = Vault.Str(command, "prewarmThread") ?? "parallel";
                var prewarmWatch = Stopwatch.StartNew();
                bool finished = false;
                Action load = delegate
                {
                    workerThread = System.Threading.Thread.CurrentThread.ManagedThreadId;
                    foreach (string model in modelList)
                    {
                        try
                        {
                            VRage.Game.Models.MyModel data = VRage.Game.Models.MyModels.GetModelOnlyData(model);
                            if (data == null) { failed++; continue; }
                            loaded++;
                            if (data.HavokData != null && data.HavokData.Length > 0 && data.HavokCollisionShapes == null) missingShapes++;
                        }
                        catch (Exception error)
                        {
                            failed++;
                            if (firstError == null) firstError = error.GetType().Name + ": " + error.Message;
                        }
                    }

                    finished = true;
                };
                if (prewarmThread == "task") System.Threading.Tasks.Task.Run(load);
                else MyAPIGateway.Parallel.Start(load);
                int prewarmFrames = 0;
                while (!System.Threading.Volatile.Read(ref finished) && prewarmFrames < 3600)
                {
                    prewarmFrames++;
                    yield return null;
                }

                result["prewarm"] = new Dictionary<string, object>
                {
                    { "models", modelList.Count }, { "loaded", loaded }, { "failed", failed }, { "firstError", firstError },
                    { "thread", prewarmThread }, { "modelsWithoutCollisionShapes", missingShapes },
                    { "wallMs", prewarmWatch.Elapsed.TotalMilliseconds }, { "frames", prewarmFrames },
                    { "completed", finished }, { "workerThread", workerThread },
                    { "gameThread", System.Threading.Thread.CurrentThread.ManagedThreadId },
                };
            }

            // Final frame: the checks that must hold at the moment of the spawn.
            slice.Restart();
            OriginalPresent(manifest, present0, result);
            if (present0.Count > 0)
            {
                result["originalEntitiesPresent"] = present0;
                Refuse(result, "original-exists", "the archived original appeared during preflight");
                yield break;
            }

            List<long> lineage = RestoreGuard.LiveCopies(RestoreGuard.ReadJournals(_root, archiveId), requestId, Exists, delegate (string other) { return SplitPieces(archiveId, other); });
            if (lineage.Count > 0)
            {
                result["copyEntityIds"] = IdList(lineage);
                Refuse(result, "copy-exists", "a grid restored from this archive appeared during preflight");
                yield break;
            }

            if (attempts > 1 || Vault.Bool(command, "prewarm"))
            {
                Dictionary<string, object> recheck = PlacementCheck(manifest, delta);
                if (!Vault.Bool(recheck, "clear")) { result["placement"] = recheck; Refuse(result, "placement-occupied", "the chosen position became occupied"); yield break; }
            }

            // L2-33 (CONCEALMENT.md section 5.2): a concealed grid has no physics body, so the
            // restored grid could come to rest on one and fall through. Reveal every concealed
            // group around the spawn spot and hold each until the restored grid has settled.
            // Concealment absent: nothing is asked and nothing changes.
            List<ConcealLink.Hold> concealHolds = RevealAroundSpawn(manifest, archivedBuilders, origin, delta, archiveId, result);

            preflightGameThreadMs += slice.Elapsed.TotalMilliseconds;
            double preflightMs = preflightGameThreadMs;
            result["preflightWorstSliceMs"] = Math.Max(preflightWorstSliceMs, slice.Elapsed.TotalMilliseconds);

            // Journal before mutation: a crash after this line leaves "started".
            var record = new Dictionary<string, object>
            {
                { "schema", Vault.JournalSchema },
                { "archiveId", archiveId },
                { "requestId", requestId },
                { "attempt", attempt },
                { "mode", placementMode },
                { "placementDelta", new object[] { delta.X, delta.Y, delta.Z } },
                { "state", "started" },
                { "startedUnixMs", NowMs() },
                { "requestedBy", requestedBy },
                { "playerLimited", limited },
            };
            Vault.WriteAtomic(journalPath, BackupPlugin.Json(record));
            // The cooldown starts with the attempt, so a crash mid-spawn still counts.
            if (limited) RestoreGuard.RecordRestore(_root, guard.Steam, NowMs());

            var spawnWatch = Stopwatch.StartNew();
            List<MyObjectBuilder_CubeGrid> builders = ReadPayload(Vault.PayloadPath(_root, archiveId));
            double decodeMs = spawnWatch.Elapsed.TotalMilliseconds;
            spawnWatch.Restart();
            var oldIds = new List<long>();
            var entities = new List<MyObjectBuilder_EntityBase>();
            foreach (MyObjectBuilder_CubeGrid builder in builders)
            {
                oldIds.Add(builder.EntityId);
                builder.LinearVelocity = Vector3.Zero;
                builder.AngularVelocity = Vector3.Zero;
                if (delta != Vector3D.Zero && builder.PositionAndOrientation.HasValue)
                {
                    MyPositionAndOrientation pose = builder.PositionAndOrientation.Value;
                    pose.Position = (Vector3D)pose.Position + delta;
                    builder.PositionAndOrientation = pose;
                }

                entities.Add(builder);
            }

            MyAPIGateway.Entities.RemapObjectBuilderCollection(entities);
            // L2-12: the block refresh hook sees these grids as a restore (no swaps by default).
            foreach (MyObjectBuilder_CubeGrid builder in builders) BlockRefresh.Tag(builder, "restore");
            double remapMs = spawnWatch.Elapsed.TotalMilliseconds;
            string strategy = Vault.Str(command, "strategy") ?? "parallel";
            result["strategy"] = strategy;
            record["strategy"] = strategy;
            var created = new List<long>();
            var mapping = new Dictionary<string, object>();
            var perGrid = new List<object>();
            for (int i = 0; i < builders.Count; i++) mapping[Id(oldIds[i])] = Id(builders[i].EntityId);

            if (strategy == "parallel")
            {
                // Entity construction (block init, model and physics shape data) runs on a
                // worker; the engine adds each entity to the scene on the game thread.
                var done = new bool[builders.Count];
                var addedAt = new long[builders.Count];
                for (int i = 0; i < builders.Count; i++)
                {
                    int index = i;
                    MyAPIGateway.Entities.CreateFromObjectBuilderParallel(builders[i], true, delegate (IMyEntity entity)
                    {
                        done[index] = true;
                        addedAt[index] = Frame();
                    });
                }

                double queuedMs = spawnWatch.Elapsed.TotalMilliseconds - remapMs;
                int waited = 0;
                while (waited < 1800)
                {
                    bool all = true;
                    foreach (bool d in done) all &= d;
                    if (all) break;
                    waited++;
                    yield return null;
                }

                for (int i = 0; i < builders.Count; i++)
                {
                    if (done[i]) created.Add(builders[i].EntityId);
                    perGrid.Add(new Dictionary<string, object> { { "grid", Id(builders[i].EntityId) }, { "blocks", builders[i].CubeBlocks == null ? 0 : builders[i].CubeBlocks.Count }, { "addedFrame", addedAt[i] }, { "added", done[i] } });
                }

                result["parallelQueueGameThreadMs"] = queuedMs;
                result["framesUntilAllAdded"] = waited;
            }
            else if (strategy == "async")
            {
                // Grid Init runs on Keen's entity-creation thread (MyEntities.CreateAsync),
                // which the parallel-update drain does not wait on, so the game thread never
                // spins for the whole Init. Each grid is then added to the scene by us, one
                // admission at a time, under the process-wide SpawnBudget.
                SpawnBudget budget = Budget();
                var ready = new VRage.Game.Entity.MyEntity[builders.Count];
                var readyAt = new long[builders.Count];
                var added = new bool[builders.Count];
                var waitedFor = new int[builders.Count];
                var addMs = new double[builders.Count];
                var reasons = new string[builders.Count];
                long queuedFrame = Frame();
                for (int i = 0; i < builders.Count; i++)
                {
                    int index = i;
                    Sandbox.Game.Entities.MyEntities.CreateAsync(builders[i], false, delegate (VRage.Game.Entity.MyEntity entity)
                    {
                        ready[index] = entity;
                        readyAt[index] = Frame();
                    });
                }

                double queuedMs = spawnWatch.Elapsed.TotalMilliseconds - remapMs;
                // The budget unit is the whole linked group, added in one frame. Adding
                // mechanically linked grids in different frames left the 2,187-block
                // platform outside its group (live run sliceg-perf-fleet-2, G3/G4/G6):
                // Keen's own paste also adds a group's grids together.
                int groupBlocks = 0;
                for (int i = 0; i < builders.Count; i++) groupBlocks += builders[i].CubeBlocks == null ? 0 : builders[i].CubeBlocks.Count;
                int waited = 0, remaining = builders.Count, deferred = 0;
                string reason = null;
                while (remaining > 0 && waited < 1800)
                {
                    bool allReady = true;
                    for (int i = 0; i < builders.Count; i++) if (ready[i] == null) allReady = false;
                    if (allReady)
                    {
                        SpawnBudget.Admission admission = budget.TryAdmit(Frame(), EstimateAddMs(groupBlocks), deferred);
                        if (admission.Admitted)
                        {
                            var group = Stopwatch.StartNew();
                            for (int i = 0; i < builders.Count; i++)
                            {
                                var one = Stopwatch.StartNew();
                                Sandbox.Game.Entities.MyEntities.Add(ready[i], true);
                                addMs[i] = one.Elapsed.TotalMilliseconds;
                                reasons[i] = admission.Reason;
                                waitedFor[i] = deferred;
                                added[i] = true;
                                remaining--;
                                created.Add(ready[i].EntityId);
                            }

                            double groupMs = group.Elapsed.TotalMilliseconds;
                            budget.Charge(Frame(), groupMs);
                            LearnAddMs(groupBlocks, groupMs);
                            reason = admission.Reason;
                            result["groupAddMs"] = groupMs;
                            break;
                        }

                        deferred++;
                    }

                    waited++;
                    yield return null;
                }

                result["groupAdmission"] = reason;
                result["groupDeferredFrames"] = deferred;
                for (int i = 0; i < builders.Count; i++)
                {
                    perGrid.Add(new Dictionary<string, object>
                    {
                        { "grid", Id(builders[i].EntityId) }, { "blocks", builders[i].CubeBlocks == null ? 0 : builders[i].CubeBlocks.Count },
                        { "initFrames", ready[i] == null ? -1 : readyAt[i] - queuedFrame }, { "added", added[i] },
                        { "addMs", addMs[i] }, { "deferredFrames", waitedFor[i] }, { "admission", reasons[i] },
                        { "physics", ready[i] != null && ready[i].Physics != null && ready[i].Physics.Enabled },
                    });
                }

                result["asyncQueueGameThreadMs"] = queuedMs;
                result["framesUntilAllAdded"] = waited;
                result["spawnBudget"] = BudgetView(budget);
                if (remaining > 0)
                {
                    // Never leave a created-but-unadded grid behind: close what we hold.
                    foreach (VRage.Game.Entity.MyEntity entity in ready) if (entity != null && !entity.InScene) entity.Close();
                }
            }
            else
            {
                for (int i = 0; i < builders.Count; i++)
                {
                    var one = Stopwatch.StartNew();
                    IMyEntity entity;
                    double createOnly = 0;
                    if (strategy == "split")
                    {
                        entity = MyAPIGateway.Entities.CreateFromObjectBuilder(builders[i]);
                        createOnly = one.Elapsed.TotalMilliseconds;
                        if (entity != null) MyAPIGateway.Entities.AddEntity(entity, true);
                    }
                    else
                    {
                        entity = MyAPIGateway.Entities.CreateFromObjectBuilderAndAdd(builders[i]);
                    }

                    perGrid.Add(new Dictionary<string, object>
                    {
                        { "grid", Id(builders[i].EntityId) },
                        { "blocks", builders[i].CubeBlocks == null ? 0 : builders[i].CubeBlocks.Count },
                        { "totalMs", one.Elapsed.TotalMilliseconds },
                        { "createMs", createOnly },
                        { "addMs", strategy == "split" ? one.Elapsed.TotalMilliseconds - createOnly : 0 },
                    });
                    if (entity != null) created.Add(entity.EntityId);

                    // "spread": one grid per frame, so the worst frame is the largest grid.
                    if (strategy == "spread" && i + 1 < builders.Count) yield return null;
                }
            }

            result["perGrid"] = perGrid;
            double createMs = spawnWatch.Elapsed.TotalMilliseconds;
            record["state"] = "spawned";
            record["spawnedEntityIds"] = IdList(created);
            record["sourceToRestored"] = mapping;
            record["spawnedUnixMs"] = NowMs();
            Vault.WriteAtomic(journalPath, BackupPlugin.Json(record));

            // Links (rotor tops, connectors) attach over the next frames; wait for the
            // restored group to reach the archived structure.
            int frames = 0;
            string lastDigest = null;
            GridFingerprint.StructureResult restored = null;
            var linkWatch = new Stopwatch();
            while (frames < LinkWaitFrames)
            {
                yield return null;
                frames++;
                linkWatch.Start();
                var check = Stopwatch.StartNew();
                List<IMyCubeGrid> present = PresentGrids(created);
                if (present.Count == created.Count)
                {
                    restored = GridFingerprint.Structure(EngineGridReader.FromLive(present, EngineGridReader.SteamOwner));
                    lastDigest = restored.Digest;
                }

                linkWatch.Stop();
                // Other spawners see this game-thread spend (it is not gated: it is the proof).
                Budget().Charge(Frame(), check.Elapsed.TotalMilliseconds);
                if (lastDigest == digest) break;
            }

            // L2-33: the restored grid has settled (or the wait ran out): the neighbours may conceal again.
            ConcealLink.Current.ReleaseAll(concealHolds);
            bool match = lastDigest == digest;
            if (!match && restored != null)
            {
                List<MyObjectBuilder_CubeGrid> archived = ReadPayload(Vault.PayloadPath(_root, archiveId));
                GridFingerprint.StructureResult expected = GridFingerprint.Structure(EngineGridReader.FromBuilders(archived, EngineGridReader.SteamOwner));
                result["differences"] = GridFingerprint.Differences(expected.Lines, restored.Lines, 20);
            }

            List<IMyCubeGrid> final = PresentGrids(created);
            GridGroupShape finalShape = EngineGridReader.FromLive(final, EngineGridReader.SteamOwner);
            record["state"] = match ? "verified" : "spawned-mismatch";
            record["verifiedUnixMs"] = NowMs();
            record["restoredStructure"] = lastDigest;
            Vault.WriteAtomic(journalPath, BackupPlugin.Json(record));

            result["spawnedEntityIds"] = IdList(created);
            TrackSplits(archiveId + "/" + requestId, final, journalPath);
            Expect(created, true, "restore " + archiveId + "/" + requestId);
            result["sourceToRestored"] = mapping;
            result["restoredStructure"] = lastDigest;
            result["structureMatches"] = match;
            result["owner"] = MajorityOwner(finalShape);
            result["expectedOwner"] = Vault.Str(manifest, "owner");
            result["timings"] = new Dictionary<string, object>
            {
                { "preflightGameThreadMs", preflightMs },
                { "decodeMs", decodeMs },
                { "remapGameThreadMs", remapMs },
                { "createWallMs", createMs },
                { "framesUntilStructureMatched", frames },
                { "linkCheckGameThreadMs", linkWatch.Elapsed.TotalMilliseconds },
            };
            result["outcome"] = match ? "restored" : "restored-mismatch";
        }

        // ------------------------------------------------------------------
        // Helpers
        // ------------------------------------------------------------------

        /// <summary>L2-33: how far past the restored group's own extent concealed neighbours are revealed.</summary>
        internal const double RestoreRevealMarginM = 200;
        /// <summary>L2-33: the neighbours' lease; the spawn and link wait take well under a minute.</summary>
        private const int RestoreLeaseSeconds = 300;

        /// <summary>
        /// L2-33: revealNear(spot, restoredRadius + 200 m), then a lease (no further reveal) on
        /// each grid that was concealed inside that sphere. Returns the leases to release after
        /// the restored grid settles; empty when concealment is absent.
        /// </summary>
        private static List<ConcealLink.Hold> RevealAroundSpawn(Dictionary<string, object> manifest, List<MyObjectBuilder_CubeGrid> archived, Vector3D origin, Vector3D delta, string archiveId, Dictionary<string, object> result)
        {
            var holds = new List<ConcealLink.Hold>();
            ConcealLink conceal = ConcealLink.Current;
            if (!conceal.Present) return holds;
            double memberRadius = 0;
            foreach (Dictionary<string, object> member in Vault.List(manifest, "members"))
            {
                if (member.ContainsKey("radiusM")) memberRadius = Math.Max(memberRadius, Convert.ToDouble(member["radiusM"], CultureInfo.InvariantCulture));
            }

            double spread = 0;
            foreach (MyObjectBuilder_CubeGrid grid in archived)
            {
                if (grid.PositionAndOrientation.HasValue) spread = Math.Max(spread, Vector3D.Distance((Vector3D)grid.PositionAndOrientation.Value.Position, origin));
            }

            Vector3D spot = origin + delta;
            double radius = spread + memberRadius + RestoreRevealMarginM;
            var sphere = new BoundingSphereD(spot, radius);
            var concealed = new List<long>();
            foreach (IMyEntity entity in MyAPIGateway.Entities.GetEntitiesInSphere(ref sphere))
            {
                var grid = entity as IMyCubeGrid;
                if (grid != null && !grid.MarkedForClose && conceal.IsConcealed(grid.EntityId)) concealed.Add(grid.EntityId);
            }

            string reason = "restore " + archiveId;
            int revealed = conceal.RevealNear(spot.X, spot.Y, spot.Z, radius, reason);
            int failed = 0;
            foreach (long id in concealed)
            {
                ConcealLink.Hold hold = conceal.Lease(id, reason, RestoreLeaseSeconds, false);
                if (hold.Held) holds.Add(hold);
                else if (hold.Failed) failed++;
            }

            result["conceal"] = new Dictionary<string, object>
            {
                { "radiusM", Math.Round(radius, 1) }, { "revealed", revealed }, { "concealedGridsNear", concealed.Count },
                { "held", holds.Count }, { "leaseFailed", failed },
            };
            return holds;
        }

        private static void Refuse(Dictionary<string, object> result, string code, string detail)
        {
            result["outcome"] = "refused";
            result["reason"] = code;
            result["detail"] = detail;
        }

        // ------------------------------------------------------------------
        // Spawn budget
        // ------------------------------------------------------------------

        /// <summary>Learned cost of one MyEntities.Add, per block (EMA).</summary>
        private static double _addMsPerBlock = 0.01;

        private static SpawnBudget Budget()
        {
            double budgetMs = SpawnBudget.DefaultBudgetMsPerFrame;
            string text = Environment.GetEnvironmentVariable("HEIMDALL_SPAWN_BUDGET_MS");
            double parsed;
            if (!string.IsNullOrEmpty(text) && double.TryParse(text, NumberStyles.Float, CultureInfo.InvariantCulture, out parsed) && parsed >= 1 && parsed <= 1000) budgetMs = parsed;
            return SpawnBudget.Shared(budgetMs, SpawnBudget.DefaultMaxDeferFrames);
        }

        private static double EstimateAddMs(int blocks)
        {
            return Math.Max(0.5, blocks * _addMsPerBlock);
        }

        private static void LearnAddMs(int blocks, double ms)
        {
            if (blocks < 50) return;
            _addMsPerBlock = 0.7 * _addMsPerBlock + 0.3 * (ms / blocks);
        }

        private static Dictionary<string, object> BudgetView(SpawnBudget budget)
        {
            return new Dictionary<string, object>
            {
                { "slot", SpawnBudget.SlotKey }, { "budgetMsPerFrame", budget.BudgetMsPerFrame },
                { "unitsAdmitted", budget.UnitsAdmitted }, { "unitsForced", budget.UnitsForced },
                { "totalChargedMs", budget.TotalChargedMs }, { "addMsPerBlock", _addMsPerBlock },
            };
        }

        /// <summary>The codec new archives use. Old archives (no header) still read unchanged.</summary>
        public const string DefaultPayloadCodec = "deflate-fastest";

        internal sealed class PayloadWrite
        {
            public string Error;
            public string Codec;
            public string StoredSha256;
            public long StoredBytes;
            public long DecodedBytes;
            public string DecodedSha256;
            public double SerializeMs;
            public double EncodeMs;
            public double HashMs;
            public double WriteMs;
            public bool OnGameThread;
        }

        /// <summary>Worker-safe: serializes builders the caller owns, encodes, hashes and writes atomically.</summary>
        internal static PayloadWrite WritePayloadInMemory(string path, MyObjectBuilder_Definitions definitions, byte codec, System.IO.Compression.CompressionLevel level)
        {
            var write = new PayloadWrite { OnGameThread = false };
            var watch = Stopwatch.StartNew();
            byte[] raw;
            using (var stream = new MemoryStream(256 * 1024))
            {
                if (!VRage.ObjectBuilders.Private.MyObjectBuilderSerializerKeen.SerializePB(stream, definitions)) { write.Error = "SerializePB(stream) returned false"; return write; }
                raw = stream.ToArray();
            }

            write.SerializeMs = watch.Elapsed.TotalMilliseconds;
            watch.Restart();
            byte[] stored = PayloadCodec.Encode(raw, codec, level);
            write.EncodeMs = watch.Elapsed.TotalMilliseconds;
            watch.Restart();
            write.StoredSha256 = GridFingerprint.Payload(stored);
            write.DecodedSha256 = GridFingerprint.Payload(raw);
            write.HashMs = watch.Elapsed.TotalMilliseconds;
            watch.Restart();
            Vault.WriteAtomicBytes(path, stored);
            write.WriteMs = watch.Elapsed.TotalMilliseconds;
            write.Codec = PayloadCodec.CodecName(codec);
            write.StoredBytes = stored.Length;
            write.DecodedBytes = raw.Length;
            return write;
        }

        /// <summary>The pre-slice-G path, kept for lab A/B: Keen writes a temporary file on the game thread.</summary>
        private static PayloadWrite WritePayloadViaFile(string path, MyObjectBuilder_Definitions definitions)
        {
            var write = new PayloadWrite { OnGameThread = true, Codec = "legacy" };
            var watch = Stopwatch.StartNew();
            string temporary = path + ".tmp";
            if (!MyObjectBuilderSerializer.SerializePB(temporary, false, definitions)) { write.Error = "SerializePB returned false"; return write; }
            File.Move(temporary, path);
            write.SerializeMs = watch.Elapsed.TotalMilliseconds;
            watch.Restart();
            write.StoredSha256 = GridFingerprint.PayloadOfFile(path);
            write.DecodedSha256 = write.StoredSha256;
            write.HashMs = watch.Elapsed.TotalMilliseconds;
            write.StoredBytes = new FileInfo(path).Length;
            write.DecodedBytes = write.StoredBytes;
            return write;
        }

        /// <summary>Decodes stored payload bytes (codec v1 or legacy raw) into the archived members.</summary>
        internal static List<MyObjectBuilder_CubeGrid> DecodePayload(byte[] stored, out string codec, out string problem)
        {
            codec = null;
            problem = null;
            byte[] raw;
            try
            {
                PayloadCodec.Decoded decoded = PayloadCodec.Decode(stored);
                codec = decoded.Codec;
                raw = decoded.Bytes;
            }
            catch (PayloadCodec.CodecException error)
            {
                problem = error.Code;
                return null;
            }

            MyObjectBuilder_Definitions definitions;
            ulong size;
            if (!MyObjectBuilderSerializer.DeserializePB(raw, out definitions, out size) || definitions == null ||
                definitions.ShipBlueprints == null || definitions.ShipBlueprints.Length != 1 || definitions.ShipBlueprints[0].CubeGrids == null)
            {
                problem = "protobuf";
                return null;
            }

            return new List<MyObjectBuilder_CubeGrid>(definitions.ShipBlueprints[0].CubeGrids);
        }

        private static List<MyObjectBuilder_CubeGrid> ReadPayload(string path)
        {
            if (!File.Exists(path)) return null;
            string codec, problem;
            return DecodePayload(File.ReadAllBytes(path), out codec, out problem);
        }

        private static List<Dictionary<string, object>> RequiredDefinitions(List<MyObjectBuilder_CubeGrid> builders)
        {
            var seen = new SortedDictionary<string, Dictionary<string, object>>(StringComparer.Ordinal);
            foreach (MyObjectBuilder_CubeGrid grid in builders)
            {
                if (grid.CubeBlocks == null) continue;
                foreach (MyObjectBuilder_CubeBlock cube in grid.CubeBlocks)
                {
                    var id = new MyDefinitionId(cube.TypeId, cube.SubtypeName);
                    string key = id.ToString();
                    if (seen.ContainsKey(key)) continue;
                    MyCubeBlockDefinition definition;
                    string mod = null;
                    if (MyDefinitionManager.Static.TryGetCubeBlockDefinition(id, out definition) && definition != null && definition.Context != null && !definition.Context.IsBaseGame)
                    {
                        mod = definition.Context.ModId;
                    }

                    seen[key] = new Dictionary<string, object> { { "id", key }, { "modId", mod }, { "version", null } };
                }
            }

            return new List<Dictionary<string, object>>(seen.Values);
        }

        private static bool DefinitionLoaded(string id)
        {
            MyDefinitionId parsed;
            if (string.IsNullOrEmpty(id) || !MyDefinitionId.TryParse(id, out parsed)) return false;
            MyCubeBlockDefinition definition;
            return MyDefinitionManager.Static.TryGetCubeBlockDefinition(parsed, out definition) && definition != null;
        }

        /// <summary>
        /// Original-position placement. Broad phase: grids and characters inside each
        /// archived member's bounding sphere. Narrow phase: every cell of every
        /// nearby block (and every character position) is mapped into the archived
        /// member's grid coordinates and tested against the cells the archived
        /// blocks occupy. Only a real cell overlap blocks the restore; a ship parked
        /// in a hangar or beside the station does not. Voxels are not checked.
        /// </summary>
        private Dictionary<string, object> PlacementCheck(Dictionary<string, object> manifest, Vector3D delta)
        {
            var watch = Stopwatch.StartNew();
            var blockers = new List<object>();
            var nearby = new List<object>();
            List<MyObjectBuilder_CubeGrid> builders = ReadPayload(Vault.PayloadPath(_root, Vault.Str(manifest, "archiveId")));
            if (builders == null)
            {
                return new Dictionary<string, object> { { "clear", false }, { "error", "payload does not decode" } };
            }

            var slims = new List<IMySlimBlock>();
            var voxelReport = new List<object>();
            long cellsTested = 0;
            foreach (MyObjectBuilder_CubeGrid archived in builders)
            {
                if (!archived.PositionAndOrientation.HasValue) continue;
                MyPositionAndOrientation pose = archived.PositionAndOrientation.Value;
                MatrixD world = MatrixD.CreateWorld((Vector3D)pose.Position + delta, pose.Forward, pose.Up);
                MatrixD inverse = MatrixD.Invert(world);
                double cell = archived.GridSizeEnum == MyCubeSize.Large ? 2.5 : 0.5;
                HashSet<Vector3I> occupied = OccupiedCells(archived);

                // Voxels: at the original position a member may overlap rock no more
                // than it did at capture (stations are built into asteroids); anywhere
                // else it must not overlap at all.
                int inside = VoxelPointsInside(archived, delta);
                int allowed = 0;
                bool atOriginal = delta.LengthSquared() < 1e-6;
                if (atOriginal)
                {
                    Dictionary<string, object> member = null;
                    foreach (Dictionary<string, object> candidate in Vault.List(manifest, "members"))
                    {
                        if (Vault.Str(candidate, "sourceEntityId") == Id(archived.EntityId)) member = candidate;
                    }

                    // A baseline is only comparable when it was taken with the same sampling.
                    allowed = member != null && member.ContainsKey("voxelPointsInside") && Vault.Str(manifest, "voxelSampling") == VoxelSampling
                        ? Convert.ToInt32(member["voxelPointsInside"], CultureInfo.InvariantCulture)
                        : int.MaxValue;
                }

                voxelReport.Add(new Dictionary<string, object> { { "archivedMember", Id(archived.EntityId) }, { "pointsInside", inside }, { "allowed", allowed == int.MaxValue ? (object)"no-baseline" : allowed } });
                if (inside > allowed)
                {
                    blockers.Add(new Dictionary<string, object> { { "kind", "voxel" }, { "archivedMember", Id(archived.EntityId) }, { "overlappingCells", inside - allowed } });
                }

                // Broad phase radius: the farthest occupied cell plus one cell.
                double radius = 0;
                foreach (Vector3I c in occupied) radius = Math.Max(radius, (new Vector3D(c) * cell).Length());
                var sphere = new BoundingSphereD(world.Translation, radius + cell * 2);

                foreach (IMyEntity entity in MyAPIGateway.Entities.GetEntitiesInSphere(ref sphere))
                {
                    var character = entity as IMyCharacter;
                    if (character != null)
                    {
                        if (occupied.Contains(ToCell(character.WorldMatrix.Translation, inverse, cell)))
                        {
                            blockers.Add(Blocker(entity, "character", archived.EntityId, 1));
                        }

                        continue;
                    }

                    var grid = entity as IMyCubeGrid;
                    // L2-21: a hologram never blocks a restore (it has no physics and is not in the world's grids).
                    if (grid == null || grid.Closed || grid.MarkedForClose || IsProjection(grid)) continue;
                    nearby.Add(Id(grid.EntityId));
                    slims.Clear();
                    grid.GetBlocks(slims, null);
                    int overlaps = 0;
                    foreach (IMySlimBlock slim in slims)
                    {
                        for (int x = slim.Min.X; x <= slim.Max.X; x++)
                        for (int y = slim.Min.Y; y <= slim.Max.Y; y++)
                        for (int z = slim.Min.Z; z <= slim.Max.Z; z++)
                        {
                            cellsTested++;
                            Vector3D point = grid.GridIntegerToWorld(new Vector3I(x, y, z));
                            if (occupied.Contains(ToCell(point, inverse, cell))) overlaps++;
                        }
                    }

                    if (overlaps > 0) blockers.Add(Blocker(entity, "grid", archived.EntityId, overlaps));
                }
            }

            return new Dictionary<string, object>
            {
                { "clear", blockers.Count == 0 },
                { "blockers", blockers },
                { "nearbyGrids", nearby },
                { "cellsTested", cellsTested },
                { "voxels", voxelReport },
                { "elapsedMs", watch.Elapsed.TotalMilliseconds },
                { "checked", "cell overlap with grids and characters near each archived member; voxel content at each block's first cell" },
            };
        }

        /// <summary>
        /// How many of the grid's blocks have their first cell centre inside voxel
        /// content, with the grid moved by delta. One point per block keeps the cost
        /// near a millisecond per thousand blocks.
        /// </summary>
        /// <summary>Recorded in the manifest; a baseline from another sampling is not compared.</summary>
        internal const string VoxelSampling = "block-corners-v2";

        private static Vector3I BlockSize(MyObjectBuilder_CubeBlock cube)
        {
            MyCubeBlockDefinition definition;
            if (!MyDefinitionManager.Static.TryGetCubeBlockDefinition(new MyDefinitionId(cube.TypeId, cube.SubtypeName), out definition) || definition == null) return Vector3I.One;
            var orientation = new MyBlockOrientation(cube.BlockOrientation.Forward, cube.BlockOrientation.Up);
            Matrix rotation;
            orientation.GetMatrix(out rotation);
            return Vector3I.Round(Vector3.Abs(Vector3.TransformNormal(new Vector3(definition.Size), rotation)));
        }

        private static int VoxelPointsInside(MyObjectBuilder_CubeGrid grid, Vector3D delta)
        {
            if (grid == null || !grid.PositionAndOrientation.HasValue || grid.CubeBlocks == null) return 0;
            MyPositionAndOrientation pose = grid.PositionAndOrientation.Value;
            MatrixD world = MatrixD.CreateWorld((Vector3D)pose.Position + delta, pose.Forward, pose.Up);
            double cell = grid.GridSizeEnum == MyCubeSize.Large ? 2.5 : 0.5;
            // Per block: the centre of every corner cell of its cell box and the box
            // centre (one point for a 1x1x1 block, up to nine for a large one).
            var blockPoints = new List<Vector3D[]>(grid.CubeBlocks.Count);
            var bounds = BoundingBoxD.CreateInvalid();
            foreach (MyObjectBuilder_CubeBlock cube in grid.CubeBlocks)
            {
                Vector3I min = cube.Min;
                Vector3I max = min + BlockSize(cube) - Vector3I.One;
                var set = new List<Vector3D>(9);
                foreach (int x in new[] { min.X, max.X })
                foreach (int y in new[] { min.Y, max.Y })
                foreach (int z in new[] { min.Z, max.Z })
                {
                    Vector3D corner = Vector3D.Transform(new Vector3D(x, y, z) * cell, world);
                    if (!set.Contains(corner)) set.Add(corner);
                }

                if (min != max) set.Add(Vector3D.Transform(((new Vector3D(min) + new Vector3D(max)) / 2) * cell, world));
                foreach (Vector3D point in set) bounds.Include(point);
                blockPoints.Add(set.ToArray());
            }

            var maps = new List<IMyVoxelBase>();
            BoundingBoxD box = bounds;
            MyAPIGateway.Session.VoxelMaps.GetInstances(maps, voxel => voxel.PositionComp != null && voxel.PositionComp.WorldAABB.Intersects(box));
            int inside = 0;
            var one = new Vector3D[1];
            foreach (Vector3D[] set in blockPoints)
            {
                bool blockInside = false;
                foreach (Vector3D point in set)
                {
                    one[0] = point;
                    foreach (IMyVoxelBase map in maps)
                    {
                        var voxel = map as Sandbox.Game.Entities.MyVoxelBase;
                        if (voxel != null && voxel.PositionComp.WorldAABB.Contains(point) != ContainmentType.Disjoint && voxel.IsAnyOfPointInside(one))
                        {
                            blockInside = true;
                            break;
                        }
                    }

                    if (blockInside) break;
                }

                if (blockInside) inside++;
            }

            return inside;
        }

        /// <summary>Lab helper: the world's voxel maps (centre and half-size).</summary>
        private IEnumerator Voxels(Dictionary<string, object> result)
        {
            var maps = new List<IMyVoxelBase>();
            MyAPIGateway.Session.VoxelMaps.GetInstances(maps, voxel => true);
            var list = new List<object>();
            foreach (IMyVoxelBase map in maps)
            {
                BoundingBoxD box = map.PositionComp.WorldAABB;
                list.Add(new Dictionary<string, object>
                {
                    { "entityId", Id(map.EntityId) }, { "storage", map.StorageName },
                    { "center", new object[] { box.Center.X, box.Center.Y, box.Center.Z } },
                    { "halfExtents", new object[] { box.HalfExtents.X, box.HalfExtents.Y, box.HalfExtents.Z } },
                });
            }

            result["voxelMaps"] = list;
            result["outcome"] = "ok";
            yield break;
        }

        /// <summary>Lab helper: world positions of an archive's root grid and of its first block cell.</summary>
        private IEnumerator Anchor(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            List<MyObjectBuilder_CubeGrid> builders = ReadPayload(Vault.PayloadPath(_root, Vault.Str(command, "archiveId")));
            if (builders == null || builders.Count == 0 || !builders[0].PositionAndOrientation.HasValue || builders[0].CubeBlocks == null || builders[0].CubeBlocks.Count == 0)
            {
                Refuse(result, "archive-unusable", "no positioned grid with blocks");
                yield break;
            }

            MyPositionAndOrientation pose = builders[0].PositionAndOrientation.Value;
            MatrixD world = MatrixD.CreateWorld(pose.Position, pose.Forward, pose.Up);
            double cell = builders[0].GridSizeEnum == MyCubeSize.Large ? 2.5 : 0.5;
            Vector3I min = builders[0].CubeBlocks[0].Min;
            Vector3D anchor = Vector3D.Transform(new Vector3D(min) * cell, world);
            Vector3D root = pose.Position;
            result["root"] = new object[] { root.X, root.Y, root.Z };
            result["anchor"] = new object[] { anchor.X, anchor.Y, anchor.Z };
            result["outcome"] = "ok";
        }

        /// <summary>Target first (when allowed), then rings of 14 directions at multiples of step.</summary>
        private static IEnumerable<Vector3D> PlacementCandidates(Vector3D target, double step, bool includeTarget, int rings)
        {
            if (includeTarget) yield return target;
            var directions = new List<Vector3D>
            {
                Vector3D.Right, Vector3D.Left, Vector3D.Forward, Vector3D.Backward, Vector3D.Up, Vector3D.Down,
            };
            foreach (int x in new[] { -1, 1 }) foreach (int y in new[] { -1, 1 }) foreach (int z in new[] { -1, 1 }) directions.Add(Vector3D.Normalize(new Vector3D(x, y, z)));
            for (int ring = 1; ring <= rings; ring++)
            {
                foreach (Vector3D direction in directions) yield return target + direction * step * ring;
            }
        }

        private static IMyPlayer FindPlayer(string key)
        {
            if (string.IsNullOrEmpty(key)) return null;
            var players = new List<IMyPlayer>();
            MyAPIGateway.Players.GetPlayers(players, p => !p.IsBot);
            foreach (IMyPlayer player in players)
            {
                if (key == "id:" + Id(player.IdentityId) || key == "steam:" + player.SteamUserId.ToString(CultureInfo.InvariantCulture)) return player;
            }

            return null;
        }

        private static Dictionary<string, object> Blocker(IMyEntity entity, string kind, long archivedMember, int overlaps)
        {
            return new Dictionary<string, object>
            {
                { "entityId", Id(entity.EntityId) },
                { "kind", kind },
                { "archivedMember", Id(archivedMember) },
                { "overlappingCells", overlaps },
            };
        }

        private static Vector3I ToCell(Vector3D world, MatrixD inverse, double cell)
        {
            Vector3D local = Vector3D.Transform(world, inverse) / cell;
            return new Vector3I((int)Math.Round(local.X), (int)Math.Round(local.Y), (int)Math.Round(local.Z));
        }

        /// <summary>Every cell the archived blocks fill, using each definition's size and the block orientation.</summary>
        private static HashSet<Vector3I> OccupiedCells(MyObjectBuilder_CubeGrid grid)
        {
            var cells = new HashSet<Vector3I>();
            if (grid.CubeBlocks == null) return cells;
            foreach (MyObjectBuilder_CubeBlock cube in grid.CubeBlocks)
            {
                Vector3I min = cube.Min;
                Vector3I size = Vector3I.One;
                MyCubeBlockDefinition definition;
                if (MyDefinitionManager.Static.TryGetCubeBlockDefinition(new MyDefinitionId(cube.TypeId, cube.SubtypeName), out definition) && definition != null)
                {
                    var orientation = new MyBlockOrientation(cube.BlockOrientation.Forward, cube.BlockOrientation.Up);
                    Matrix rotation;
                    orientation.GetMatrix(out rotation);
                    Vector3 rotated = Vector3.TransformNormal(new Vector3(definition.Size), rotation);
                    size = Vector3I.Round(Vector3.Abs(rotated));
                }

                for (int x = 0; x < size.X; x++)
                for (int y = 0; y < size.Y; y++)
                for (int z = 0; z < size.Z; z++)
                {
                    cells.Add(new Vector3I(min.X + x, min.Y + y, min.Z + z));
                }
            }

            return cells;
        }

        private static double Radius(IMyCubeGrid grid)
        {
            return grid.WorldVolume.Radius;
        }

        /// <summary>"Mechanical" (rotors, pistons, hinges) or "Physical" (also connectors and landing gear). Default Physical.</summary>
        internal static GridLinkTypeEnum Link(string name)
        {
            return string.Equals(name, "Mechanical", StringComparison.OrdinalIgnoreCase) ? GridLinkTypeEnum.Mechanical : GridLinkTypeEnum.Physical;
        }

        /// <summary>The cleanup subject id for a group: the Probe observation's rule (sorted member ids, SHA-256, 16 hex).</summary>
        internal static string SubjectId(List<IMyCubeGrid> group)
        {
            var ids = new List<long>();
            foreach (IMyCubeGrid grid in group) ids.Add(grid.EntityId);
            ids.Sort();
            var text = new List<string>();
            foreach (long id in ids) text.Add(Id(id));
            using (var sha = System.Security.Cryptography.SHA256.Create())
            {
                byte[] digest = sha.ComputeHash(new System.Text.UTF8Encoding(false).GetBytes(string.Join(",", text.ToArray())));
                var hex = new System.Text.StringBuilder();
                foreach (byte b in digest) hex.Append(b.ToString("x2", CultureInfo.InvariantCulture));
                return "group-" + hex.ToString().Substring(0, 16);
            }
        }

        internal static List<IMyCubeGrid> Group(long rootId, GridLinkTypeEnum link)
        {
            IMyEntity entity;
            if (!MyAPIGateway.Entities.TryGetEntityById(rootId, out entity)) return null;
            var grid = entity as IMyCubeGrid;
            // L2-21: a projector's hologram is not a grid to archive, remove or restore over.
            if (grid == null || entity.Closed || entity.MarkedForClose || IsProjection(entity)) return null;
            var list = new List<IMyCubeGrid>();
            MyAPIGateway.GridGroups.GetGroup(grid, link, list);
            list.RemoveAll(delegate (IMyCubeGrid g) { return IsProjection(g); });
            list.Sort(delegate (IMyCubeGrid a, IMyCubeGrid b) { return a.EntityId.CompareTo(b.EntityId); });
            return list;
        }

        /// <summary>
        /// Every real grid in the world. A projector's hologram is a grid entity too (Keen spawns
        /// it from the projector's saved blueprint when the world loads, with a new entity ID),
        /// but it is not in the save's grid list and is not a ship: census, capture and removal
        /// must not count it (L6-08, Green Station's "Combatant mk.1_14" blueprint).
        /// </summary>
        private static List<IMyCubeGrid> AllGrids()
        {
            var entities = new HashSet<IMyEntity>();
            MyAPIGateway.Entities.GetEntities(entities, e => e is IMyCubeGrid && !e.Closed && !e.MarkedForClose && !IsProjection(e));
            var grids = new List<IMyCubeGrid>();
            foreach (IMyEntity entity in entities) grids.Add((IMyCubeGrid)entity);
            grids.Sort(delegate (IMyCubeGrid a, IMyCubeGrid b) { return a.EntityId.CompareTo(b.EntityId); });
            return grids;
        }

        /// <summary>A projector's hologram (a preview grid), not a real grid.</summary>
        internal static bool IsProjection(IMyEntity entity)
        {
            var grid = entity as Sandbox.Game.Entities.MyCubeGrid;
            return grid != null && (grid.IsPreview || grid.Projector != null);
        }

        internal static List<List<IMyCubeGrid>> Groups(GridLinkTypeEnum link)
        {
            var seen = new HashSet<long>();
            var groups = new List<List<IMyCubeGrid>>();
            foreach (IMyCubeGrid grid in AllGrids())
            {
                if (seen.Contains(grid.EntityId)) continue;
                List<IMyCubeGrid> group = Group(grid.EntityId, link) ?? new List<IMyCubeGrid> { grid };
                foreach (IMyCubeGrid member in group) seen.Add(member.EntityId);
                groups.Add(group);
            }

            return groups;
        }

        private static List<IMyCubeGrid> PresentGrids(List<long> ids)
        {
            var list = new List<IMyCubeGrid>();
            foreach (long id in ids)
            {
                IMyEntity entity;
                if (MyAPIGateway.Entities.TryGetEntityById(id, out entity) && entity is IMyCubeGrid && !entity.Closed && !entity.MarkedForClose)
                {
                    list.Add((IMyCubeGrid)entity);
                }
            }

            return list;
        }

        private static bool Exists(long id)
        {
            IMyEntity entity;
            return MyAPIGateway.Entities.TryGetEntityById(id, out entity) && !entity.Closed && !entity.MarkedForClose;
        }

        private static bool Occupied(List<IMyCubeGrid> group)
        {
            var blocks = new List<IMySlimBlock>();
            foreach (IMyCubeGrid grid in group)
            {
                blocks.Clear();
                grid.GetBlocks(blocks, b => b.FatBlock is Sandbox.ModAPI.IMyShipController);
                foreach (IMySlimBlock block in blocks)
                {
                    var controller = (Sandbox.ModAPI.IMyShipController)block.FatBlock;
                    if (controller.Pilot != null) return true;
                }
            }

            return false;
        }

        private static int BlockCount(IMyCubeGrid grid)
        {
            var blocks = new List<IMySlimBlock>();
            grid.GetBlocks(blocks, null);
            return blocks.Count;
        }

        private static string MajorityOwner(GridGroupShape shape)
        {
            var counts = new Dictionary<string, int>(StringComparer.Ordinal);
            foreach (GridShape grid in shape.Grids)
            {
                foreach (BlockShape block in grid.Blocks)
                {
                    if (block.Owner == null || block.Owner == "nobody") continue;
                    int n;
                    counts.TryGetValue(block.Owner, out n);
                    counts[block.Owner] = n + 1;
                }
            }

            string best = "nobody";
            int bestCount = 0;
            foreach (KeyValuePair<string, int> pair in counts)
            {
                if (pair.Value > bestCount || (pair.Value == bestCount && string.CompareOrdinal(pair.Key, best) < 0))
                {
                    best = pair.Key;
                    bestCount = pair.Value;
                }
            }

            return best;
        }

        /// <summary>
        /// original-exists: any archived original id present, or (L2-18 #8, L2-19 R3) live split
        /// pieces of them holding at least a quarter (PieceShare) of the archive's blocks.
        /// </summary>
        private void OriginalPresent(Dictionary<string, object> manifest, List<object> present, Dictionary<string, object> result)
        {
            List<long> sources = SourceIds(manifest);
            foreach (long id in sources) if (Exists(id)) present.Add(Id(id));
            if (present.Count > 0) return;
            int blocks = 0;
            var live = new List<object>();
            foreach (IMyCubeGrid piece in PresentGrids(OwnerRemoval.PiecesOf(sources)))
            {
                blocks += ((Sandbox.Game.Entities.MyCubeGrid)piece).BlocksCount;
                live.Add(Id(piece.EntityId));
            }

            if (live.Count == 0) return;
            int archived;
            int.TryParse(Vault.Str(manifest, "blockCount") ?? "0", NumberStyles.Integer, CultureInfo.InvariantCulture, out archived);
            result["livePieces"] = live;
            result["livePieceBlocks"] = blocks;
            if (RestoreGuard.PiecesHoldEnough(blocks, archived)) present.AddRange(live);
        }

        private static double MaxIntegrity(IMyCubeGrid grid)
        {
            var blocks = new List<IMySlimBlock>();
            grid.GetBlocks(blocks, null);
            double total = 0;
            foreach (IMySlimBlock block in blocks) total += block.MaxIntegrity;
            return total;
        }

        internal static List<long> SourceIds(Dictionary<string, object> manifest)
        {
            var ids = new List<long>();
            foreach (Dictionary<string, object> member in Vault.List(manifest, "members"))
            {
                ids.Add(Convert.ToInt64(Vault.Str(member, "sourceEntityId"), CultureInfo.InvariantCulture));
            }

            return ids;
        }

        private static Dictionary<string, object> WorldInfo()
        {
            return new Dictionary<string, object>
            {
                { "name", MyAPIGateway.Session.Name },
                { "worldId", MyAPIGateway.Session.WorkshopId.HasValue ? Id((long)MyAPIGateway.Session.WorkshopId.Value) : null },
                { "path", MyAPIGateway.Session.CurrentPath },
            };
        }

        private static int PlayerCount()
        {
            var players = new List<IMyPlayer>();
            MyAPIGateway.Players.GetPlayers(players);
            return players.Count;
        }

        private static List<object> IdList(IEnumerable<long> ids)
        {
            var list = new List<object>();
            foreach (long id in ids) list.Add(Id(id));
            return list;
        }

        internal static string Id(long id)
        {
            return id.ToString(CultureInfo.InvariantCulture);
        }

        private static long Frame()
        {
            try
            {
                return (long)Sandbox.MySandboxGame.Static.SimulationFrameCounter;
            }
            catch (Exception)
            {
                return -1;
            }
        }

        private static long NowMs()
        {
            return (long)(DateTime.UtcNow - new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalMilliseconds;
        }
    }
}

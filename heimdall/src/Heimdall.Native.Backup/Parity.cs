using System;
using System.Collections.Generic;
using System.Globalization;
using Heimdall.Native.Shared;
using Sandbox.Game.Entities;
using VRage.Game;
using VRage.Game.ModAPI;
using VRage.Game.ObjectBuilders.ComponentSystem;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// Answers the five live-parity questions from L2-01 against one real capture,
    /// pairing each live block with its builder by (grid entity id, Min cell):
    ///  1. aggregate inventory child order vs GetInventory(index) order
    ///  2. ShareMode of blocks without an ID module
    ///  3. Integrity/MaxIntegrity vs serialized IntegrityPercent (and build)
    ///  4. live MyDefinitionId.TypeId vs builder TypeId strings
    ///  5. empty skin: "" or null on each side
    /// </summary>
    internal static class Parity
    {
        public static Dictionary<string, object> Compare(
            List<IMyCubeGrid> group, List<MyObjectBuilder_CubeGrid> builders,
            GridGroupShape live, GridGroupShape fromBuilders,
            GridFingerprint.StructureResult liveStructure, GridFingerprint.StructureResult builderStructure)
        {
            var builderBlocks = new Dictionary<string, MyObjectBuilder_CubeBlock>(StringComparer.Ordinal);
            foreach (MyObjectBuilder_CubeGrid grid in builders)
            {
                if (grid.CubeBlocks == null) continue;
                foreach (MyObjectBuilder_CubeBlock cube in grid.CubeBlocks)
                {
                    builderBlocks[Key(grid.EntityId, cube.Min.X, cube.Min.Y, cube.Min.Z)] = cube;
                }
            }

            int paired = 0, unpaired = 0;
            int multiInventoryBlocks = 0, multiInventoryOrderMismatch = 0, multiInventoryCountMismatch = 0;
            int noIdModule = 0;
            var noIdModuleBuilderShare = new Dictionary<string, int>(StringComparer.Ordinal);
            int integrityExact = 0, integrity3dp = 0, buildExact = 0, build3dp = 0;
            double integrityMaxDiff = 0, buildMaxDiff = 0;
            int typeRawEqual = 0, typeNormalizedEqual = 0;
            var typeExamples = new List<string>();
            int liveSkinNull = 0, liveSkinEmpty = 0, builderSkinNull = 0, builderSkinEmpty = 0;

            var blocks = new List<IMySlimBlock>();
            foreach (IMyCubeGrid grid in group)
            {
                blocks.Clear();
                grid.GetBlocks(blocks, null);
                foreach (IMySlimBlock slim in blocks)
                {
                    MyObjectBuilder_CubeBlock cube;
                    if (!builderBlocks.TryGetValue(Key(grid.EntityId, slim.Min.X, slim.Min.Y, slim.Min.Z), out cube))
                    {
                        unpaired++;
                        continue;
                    }

                    paired++;

                    // 1. aggregate inventories
                    IMyCubeBlock fat = slim.FatBlock;
                    if (fat != null && fat.HasInventory && fat.InventoryCount > 1)
                    {
                        multiInventoryBlocks++;
                        List<List<string>> builderInventories = BuilderInventories(cube);
                        if (builderInventories.Count != fat.InventoryCount) multiInventoryCountMismatch++;
                        else
                        {
                            for (int i = 0; i < fat.InventoryCount; i++)
                            {
                                if (!SameItems(LiveItems(fat.GetInventory(i)), builderInventories[i]))
                                {
                                    multiInventoryOrderMismatch++;
                                    break;
                                }
                            }
                        }
                    }

                    // 2. share mode without an ID module
                    var cubeBlock = fat as MyCubeBlock;
                    if (cubeBlock == null || cubeBlock.IDModule == null)
                    {
                        noIdModule++;
                        string share = cube.ShareMode.ToString();
                        int n;
                        noIdModuleBuilderShare.TryGetValue(share, out n);
                        noIdModuleBuilderShare[share] = n + 1;
                    }

                    // 3. integrity ratios
                    float max = slim.MaxIntegrity;
                    float liveIntegrity = max > 0 ? slim.Integrity / max : 0f;
                    float liveBuild = max > 0 ? slim.BuildIntegrity / max : 0f;
                    if (liveIntegrity == cube.IntegrityPercent) integrityExact++;
                    if (Math.Round(liveIntegrity, 3, MidpointRounding.AwayFromZero) == Math.Round(cube.IntegrityPercent, 3, MidpointRounding.AwayFromZero)) integrity3dp++;
                    if (liveBuild == cube.BuildPercent) buildExact++;
                    if (Math.Round(liveBuild, 3, MidpointRounding.AwayFromZero) == Math.Round(cube.BuildPercent, 3, MidpointRounding.AwayFromZero)) build3dp++;
                    integrityMaxDiff = Math.Max(integrityMaxDiff, Math.Abs((double)liveIntegrity - cube.IntegrityPercent));
                    buildMaxDiff = Math.Max(buildMaxDiff, Math.Abs((double)liveBuild - cube.BuildPercent));

                    // 4. type id strings
                    string liveType = slim.BlockDefinition == null ? "?" : slim.BlockDefinition.Id.TypeId.ToString();
                    string builderType = cube.TypeId.ToString();
                    if (liveType == builderType) typeRawEqual++;
                    else if (typeExamples.Count < 5) typeExamples.Add(liveType + " vs " + builderType);
                    if (GridFingerprint.NormalizeType(liveType) == GridFingerprint.NormalizeType(builderType)) typeNormalizedEqual++;

                    // 5. skin
                    string liveSkin = slim.SkinSubtypeId.String;
                    if (liveSkin == null) liveSkinNull++;
                    else if (liveSkin.Length == 0) liveSkinEmpty++;
                    if (cube.SkinSubtypeId == null) builderSkinNull++;
                    else if (cube.SkinSubtypeId.Length == 0) builderSkinEmpty++;
                }
            }

            var result = new Dictionary<string, object>();
            result["pairedBlocks"] = paired;
            result["unpairedLiveBlocks"] = unpaired;
            result["builderBlocks"] = builderBlocks.Count;
            result["q1AggregateInventoryOrder"] = new Dictionary<string, object>
            {
                { "multiInventoryBlocks", multiInventoryBlocks },
                { "countMismatches", multiInventoryCountMismatch },
                { "orderMismatches", multiInventoryOrderMismatch },
            };
            result["q2ShareModeWithoutIdModule"] = new Dictionary<string, object>
            {
                { "blocksWithoutIdModule", noIdModule },
                { "builderShareModes", noIdModuleBuilderShare },
            };
            result["q3Integrity"] = new Dictionary<string, object>
            {
                { "integrityExact", integrityExact },
                { "integrityEqualAt3dp", integrity3dp },
                { "integrityMaxAbsDiff", integrityMaxDiff },
                { "buildExact", buildExact },
                { "buildEqualAt3dp", build3dp },
                { "buildMaxAbsDiff", buildMaxDiff },
            };
            result["q4TypeIdStrings"] = new Dictionary<string, object>
            {
                { "rawEqual", typeRawEqual },
                { "normalizedEqual", typeNormalizedEqual },
                { "rawExamples", typeExamples },
            };
            result["q5Skin"] = new Dictionary<string, object>
            {
                { "liveNull", liveSkinNull },
                { "liveEmpty", liveSkinEmpty },
                { "builderNull", builderSkinNull },
                { "builderEmpty", builderSkinEmpty },
            };
            result["liveStructure"] = liveStructure.Digest;
            result["builderStructure"] = builderStructure.Digest;
            result["structureEqual"] = liveStructure.Digest == builderStructure.Digest;
            result["differences"] = GridFingerprint.Differences(builderStructure.Lines, liveStructure.Lines, 20);
            return result;
        }

        private static string Key(long grid, int x, int y, int z)
        {
            return grid.ToString(CultureInfo.InvariantCulture) + "|" + x.ToString(CultureInfo.InvariantCulture) + "," +
                   y.ToString(CultureInfo.InvariantCulture) + "," + z.ToString(CultureInfo.InvariantCulture);
        }

        private static List<string> LiveItems(IMyInventory inventory)
        {
            var lines = new List<string>();
            if (inventory == null) return lines;
            var items = new List<VRage.Game.ModAPI.Ingame.MyInventoryItem>();
            inventory.GetItems(items);
            foreach (VRage.Game.ModAPI.Ingame.MyInventoryItem item in items)
            {
                lines.Add(GridFingerprint.NormalizeType(item.Type.TypeId) + "/" + item.Type.SubtypeId + "=" + item.Amount.RawValue.ToString(CultureInfo.InvariantCulture));
            }

            lines.Sort(StringComparer.Ordinal);
            return lines;
        }

        private static List<List<string>> BuilderInventories(MyObjectBuilder_CubeBlock cube)
        {
            var result = new List<List<string>>();
            if (cube.ComponentContainer == null || cube.ComponentContainer.Components == null) return result;
            foreach (MyObjectBuilder_ComponentContainer.ComponentData data in cube.ComponentContainer.Components)
            {
                var aggregate = data == null ? null : data.Component as MyObjectBuilder_InventoryAggregate;
                if (aggregate == null || aggregate.Inventories == null) continue;
                foreach (MyObjectBuilder_InventoryBase child in aggregate.Inventories)
                {
                    var lines = new List<string>();
                    var inventory = child as MyObjectBuilder_Inventory;
                    if (inventory != null && inventory.Items != null)
                    {
                        foreach (MyObjectBuilder_InventoryItem item in inventory.Items)
                        {
                            if (item == null || item.PhysicalContent == null) continue;
                            lines.Add(GridFingerprint.NormalizeType(item.PhysicalContent.TypeId.ToString()) + "/" + item.PhysicalContent.SubtypeName + "=" + item.Amount.RawValue.ToString(CultureInfo.InvariantCulture));
                        }
                    }

                    lines.Sort(StringComparer.Ordinal);
                    result.Add(lines);
                }
            }

            return result;
        }

        private static bool SameItems(List<string> a, List<string> b)
        {
            if (a.Count != b.Count) return false;
            for (int i = 0; i < a.Count; i++) if (a[i] != b[i]) return false;
            return true;
        }
    }
}

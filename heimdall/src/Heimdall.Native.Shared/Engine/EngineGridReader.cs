using System;
using System.Collections.Generic;
using Sandbox.Common.ObjectBuilders;
using Sandbox.Game.Entities;
using Sandbox.ModAPI;
using VRage;
using VRage.Game;
using VRage.Game.ModAPI;
using VRage.Game.ObjectBuilders.ComponentSystem;
using VRage.ObjectBuilders;

namespace Heimdall.Native.Shared.Engine
{
    /// <summary>
    /// Fills a <see cref="GridGroupShape"/> from the engine. Both readers apply the
    /// same owner resolver, so a live grid and the builder serialized from it at
    /// the same instant must produce the same structural digest. The live readers
    /// must run on the game thread.
    /// </summary>
    public static class EngineGridReader
    {
        /// <summary>Owner key without any engine lookup: "nobody" or "id:&lt;identityId&gt;".</summary>
        public static string IdentityOwner(long identityId)
        {
            return identityId == 0 ? "nobody" : "id:" + identityId.ToString(System.Globalization.CultureInfo.InvariantCulture);
        }

        /// <summary>
        /// Owner key that survives identity remapping between servers: the Steam id
        /// of a player identity, otherwise the identity id. Game thread only.
        /// </summary>
        public static string SteamOwner(long identityId)
        {
            if (identityId == 0) return "nobody";
            ulong steam = 0;
            try
            {
                steam = MyAPIGateway.Players == null ? 0 : MyAPIGateway.Players.TryGetSteamId(identityId);
            }
            catch (Exception)
            {
                steam = 0;
            }

            return steam != 0
                ? "steam:" + steam.ToString(System.Globalization.CultureInfo.InvariantCulture)
                : IdentityOwner(identityId);
        }

        // ----------------------------------------------------------------
        // Builder view (an archive, a payload, a save)
        // ----------------------------------------------------------------

        public static GridGroupShape FromBuilders(IEnumerable<MyObjectBuilder_CubeGrid> grids, Func<long, string> owner)
        {
            if (grids == null) throw new ArgumentNullException("grids");
            if (owner == null) owner = IdentityOwner;
            var group = new GridGroupShape();
            foreach (MyObjectBuilder_CubeGrid grid in grids)
            {
                if (grid == null) continue;
                var shape = new GridShape
                {
                    EntityId = grid.EntityId,
                    GridSize = grid.GridSizeEnum.ToString(),
                    IsStatic = grid.IsStatic,
                    DisplayName = grid.DisplayName,
                };

                if (grid.PositionAndOrientation.HasValue)
                {
                    MyPositionAndOrientation pose = grid.PositionAndOrientation.Value;
                    shape.WorldX = pose.Position.X;
                    shape.WorldY = pose.Position.Y;
                    shape.WorldZ = pose.Position.Z;
                    shape.ForwardX = pose.Forward.X;
                    shape.ForwardY = pose.Forward.Y;
                    shape.ForwardZ = pose.Forward.Z;
                    shape.UpX = pose.Up.X;
                    shape.UpY = pose.Up.Y;
                    shape.UpZ = pose.Up.Z;
                }

                if (grid.CubeBlocks != null)
                {
                    foreach (MyObjectBuilder_CubeBlock cube in grid.CubeBlocks)
                    {
                        if (cube != null) shape.Blocks.Add(FromBuilder(cube, owner));
                    }
                }

                group.Grids.Add(shape);
            }

            return group;
        }

        private static BlockShape FromBuilder(MyObjectBuilder_CubeBlock cube, Func<long, string> owner)
        {
            var block = new BlockShape
            {
                EntityId = cube.EntityId,
                TypeId = cube.TypeId.ToString(),
                SubtypeId = cube.SubtypeName ?? string.Empty,
                MinX = cube.Min.X,
                MinY = cube.Min.Y,
                MinZ = cube.Min.Z,
                Forward = (int)cube.BlockOrientation.Forward,
                Up = (int)cube.BlockOrientation.Up,
                ColorH = cube.ColorMaskHSV.X,
                ColorS = cube.ColorMaskHSV.Y,
                ColorV = cube.ColorMaskHSV.Z,
                Skin = cube.SkinSubtypeId ?? string.Empty,
                Owner = owner(cube.Owner),
                ShareMode = cube.ShareMode.ToString(),
                IntegrityRatio = cube.IntegrityPercent,
                BuildRatio = cube.BuildPercent,
            };

            var mechanical = cube as MyObjectBuilder_MechanicalConnectionBlock;
            if (mechanical != null && mechanical.TopBlockId.HasValue && mechanical.TopBlockId.Value != 0)
            {
                block.References.Add(new BlockReference("top", mechanical.TopBlockId.Value));
            }

            var top = cube as MyObjectBuilder_AttachableTopBlockBase;
            if (top != null && top.ParentEntityId != 0)
            {
                block.References.Add(new BlockReference("base", top.ParentEntityId));
            }

            var connector = cube as MyObjectBuilder_ShipConnector;
            if (connector != null && connector.ConnectedEntityId != 0)
            {
                block.References.Add(new BlockReference("connector", connector.ConnectedEntityId));
            }

            ReadBuilderInventories(cube, block);
            return block;
        }

        private static void ReadBuilderInventories(MyObjectBuilder_CubeBlock cube, BlockShape block)
        {
            if (cube.ComponentContainer == null || cube.ComponentContainer.Components == null) return;
            foreach (MyObjectBuilder_ComponentContainer.ComponentData data in cube.ComponentContainer.Components)
            {
                if (data == null || data.Component == null) continue;
                var single = data.Component as MyObjectBuilder_Inventory;
                if (single != null)
                {
                    block.Inventories.Add(FromBuilderInventory(single, 0));
                    continue;
                }

                var aggregate = data.Component as MyObjectBuilder_InventoryAggregate;
                if (aggregate != null && aggregate.Inventories != null)
                {
                    // The aggregate's child order is GetInventory(index) order.
                    int index = 0;
                    foreach (MyObjectBuilder_InventoryBase child in aggregate.Inventories)
                    {
                        var inventory = child as MyObjectBuilder_Inventory;
                        if (inventory != null) block.Inventories.Add(FromBuilderInventory(inventory, index));
                        index++;
                    }
                }
            }
        }

        private static InventoryShape FromBuilderInventory(MyObjectBuilder_Inventory inventory, int index)
        {
            var shape = new InventoryShape { Index = index };
            if (inventory.Items == null) return shape;
            foreach (MyObjectBuilder_InventoryItem item in inventory.Items)
            {
                if (item == null || item.PhysicalContent == null) continue;
                shape.Items.Add(new ItemShape(
                    item.PhysicalContent.TypeId.ToString(),
                    item.PhysicalContent.SubtypeName ?? string.Empty,
                    item.Amount.RawValue));
            }

            return shape;
        }

        // ----------------------------------------------------------------
        // Live view (game thread)
        // ----------------------------------------------------------------

        public static GridGroupShape FromLive(IEnumerable<IMyCubeGrid> grids, Func<long, string> owner)
        {
            if (grids == null) throw new ArgumentNullException("grids");
            if (owner == null) owner = IdentityOwner;
            var group = new GridGroupShape();
            var blocks = new List<IMySlimBlock>();
            var items = new List<VRage.Game.ModAPI.Ingame.MyInventoryItem>();
            foreach (IMyCubeGrid grid in grids)
            {
                if (grid == null) continue;
                var shape = new GridShape
                {
                    EntityId = grid.EntityId,
                    GridSize = grid.GridSizeEnum.ToString(),
                    IsStatic = grid.IsStatic,
                    DisplayName = grid.DisplayName,
                };

                VRageMath.MatrixD world = grid.WorldMatrix;
                shape.WorldX = world.Translation.X;
                shape.WorldY = world.Translation.Y;
                shape.WorldZ = world.Translation.Z;
                shape.ForwardX = (float)world.Forward.X;
                shape.ForwardY = (float)world.Forward.Y;
                shape.ForwardZ = (float)world.Forward.Z;
                shape.UpX = (float)world.Up.X;
                shape.UpY = (float)world.Up.Y;
                shape.UpZ = (float)world.Up.Z;

                blocks.Clear();
                grid.GetBlocks(blocks, null);
                foreach (IMySlimBlock slim in blocks)
                {
                    if (slim == null || slim.IsDestroyed) continue;
                    shape.Blocks.Add(FromLiveBlock(slim, owner, items));
                }

                group.Grids.Add(shape);
            }

            return group;
        }

        private static BlockShape FromLiveBlock(IMySlimBlock slim, Func<long, string> owner, List<VRage.Game.ModAPI.Ingame.MyInventoryItem> items)
        {
            IMyCubeBlock fat = slim.FatBlock;
            MyDefinitionId id = slim.BlockDefinition == null ? default(MyDefinitionId) : slim.BlockDefinition.Id;
            float max = slim.MaxIntegrity;
            var block = new BlockShape
            {
                EntityId = fat == null ? 0 : fat.EntityId,
                TypeId = slim.BlockDefinition == null ? "?" : id.TypeId.ToString(),
                SubtypeId = slim.BlockDefinition == null ? "?" : id.SubtypeName ?? string.Empty,
                MinX = slim.Min.X,
                MinY = slim.Min.Y,
                MinZ = slim.Min.Z,
                Forward = (int)slim.Orientation.Forward,
                Up = (int)slim.Orientation.Up,
                ColorH = slim.ColorMaskHSV.X,
                ColorS = slim.ColorMaskHSV.Y,
                ColorV = slim.ColorMaskHSV.Z,
                Skin = slim.SkinSubtypeId.String ?? string.Empty,
                Owner = owner(slim.OwnerId),
                ShareMode = "None",
                IntegrityRatio = max > 0 ? slim.Integrity / max : 0f,
                BuildRatio = max > 0 ? slim.BuildIntegrity / max : 0f,
            };

            if (fat == null) return block;

            var cube = fat as MyCubeBlock;
            if (cube != null && cube.IDModule != null) block.ShareMode = cube.IDModule.ShareMode.ToString();

            var mechanical = fat as IMyMechanicalConnectionBlock;
            if (mechanical != null && mechanical.Top != null) block.References.Add(new BlockReference("top", mechanical.Top.EntityId));

            var top = fat as IMyAttachableTopBlock;
            if (top != null && top.Base != null) block.References.Add(new BlockReference("base", top.Base.EntityId));

            var connector = fat as IMyShipConnector;
            if (connector != null && connector.OtherConnector != null) block.References.Add(new BlockReference("connector", connector.OtherConnector.EntityId));

            if (!fat.HasInventory) return block;
            for (int index = 0; index < fat.InventoryCount; index++)
            {
                IMyInventory inventory = fat.GetInventory(index);
                if (inventory == null) continue;
                var shape = new InventoryShape { Index = index };
                items.Clear();
                inventory.GetItems(items);
                foreach (VRage.Game.ModAPI.Ingame.MyInventoryItem item in items)
                {
                    shape.Items.Add(new ItemShape(item.Type.TypeId, item.Type.SubtypeId, item.Amount.RawValue));
                }

                block.Inventories.Add(shape);
            }

            return block;
        }
    }
}

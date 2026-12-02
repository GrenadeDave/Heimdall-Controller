using System.Collections.Generic;

namespace Heimdall.Native.Shared
{
    // Engine-neutral view of a connected grid group. The engine readers in
    // Engine/ fill it from a live IMyCubeGrid or from a MyObjectBuilder_CubeGrid,
    // so both views go through one canonicalization. Offline fixtures fill it
    // directly. Entity ids are carried only so references can be resolved; no
    // digest ever includes an entity id or a world position.
    //
    // Source must stay C# 5 compatible: verification compiles it with the
    // .NET Framework csc.

    /// <summary>A connected group of grids (mechanical and connector links).</summary>
    public sealed class GridGroupShape
    {
        /// <summary>Heimdall-minted id of the group. Optional; feeds the identity digest only.</summary>
        public string LogicalGroupId;

        public readonly List<GridShape> Grids = new List<GridShape>();
    }

    public sealed class GridShape
    {
        /// <summary>Heimdall-minted id of this grid. Feeds the identity digest only.</summary>
        public string LogicalGridId;

        /// <summary>Engine entity id. Used to resolve references; never hashed.</summary>
        public long EntityId;

        /// <summary>"Large" or "Small" (the MyCubeSize enum name).</summary>
        public string GridSize;

        public bool IsStatic;

        /// <summary>Display name. Excluded from the structural digest (players rename grids).</summary>
        public string DisplayName;

        /// <summary>World position and forward/up of the grid. Carried for placement checks; never hashed.</summary>
        public double WorldX, WorldY, WorldZ;
        public float ForwardX, ForwardY, ForwardZ, UpX, UpY, UpZ;

        public readonly List<BlockShape> Blocks = new List<BlockShape>();
    }

    public sealed class BlockShape
    {
        /// <summary>Engine entity id of the fat block, 0 for armour. Never hashed.</summary>
        public long EntityId;

        /// <summary>Definition type id, with or without the "MyObjectBuilder_" prefix.</summary>
        public string TypeId;

        /// <summary>Definition subtype; empty is legal (many vanilla types have no subtype).</summary>
        public string SubtypeId;

        /// <summary>Minimum cell, grid-local. This is what the engine serializes as CubeBlock.Min.</summary>
        public int MinX, MinY, MinZ;

        /// <summary>Base6Directions.Direction values of the block orientation.</summary>
        public int Forward, Up;

        /// <summary>ColorMaskHSV as stored by the engine.</summary>
        public float ColorH, ColorS, ColorV;

        public string Skin;

        /// <summary>Canonical owner key from the reader's resolver (for example "steam:7656…", "id:144…", "nobody").</summary>
        public string Owner;

        /// <summary>MyOwnershipShareModeEnum name ("None", "Faction", "All").</summary>
        public string ShareMode;

        /// <summary>Integrity / MaxIntegrity and BuildIntegrity / MaxIntegrity, as the engine stores them.</summary>
        public float IntegrityRatio, BuildRatio;

        public readonly List<BlockReference> References = new List<BlockReference>();

        public readonly List<InventoryShape> Inventories = new List<InventoryShape>();
    }

    /// <summary>A link from this block to another entity: rotor top, top's base, connector partner.</summary>
    public sealed class BlockReference
    {
        /// <summary>"top", "base" or "connector". Part of the canonical line.</summary>
        public string Role;

        /// <summary>Entity id of the target block. Resolved to grid index + cell; never hashed.</summary>
        public long TargetEntityId;

        public BlockReference() { }

        public BlockReference(string role, long target)
        {
            Role = role;
            TargetEntityId = target;
        }
    }

    public sealed class InventoryShape
    {
        /// <summary>Index as IMyCubeBlock.GetInventory(index) sees it.</summary>
        public int Index;

        public readonly List<ItemShape> Items = new List<ItemShape>();
    }

    public sealed class ItemShape
    {
        public string TypeId;
        public string SubtypeId;

        /// <summary>MyFixedPoint.RawValue (amount × 1,000,000).</summary>
        public long RawAmount;

        public ItemShape() { }

        public ItemShape(string typeId, string subtypeId, long rawAmount)
        {
            TypeId = typeId;
            SubtypeId = subtypeId;
            RawAmount = rawAmount;
        }
    }
}

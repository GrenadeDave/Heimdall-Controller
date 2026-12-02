using System.Collections.Generic;
using VRage.Game;

namespace Heimdall.Native.Destination
{
    /// <summary>
    /// F2, engine side of <see cref="CharacterFingerprint"/>: the inventory
    /// lines of a character builder. Source and destination both read a
    /// builder (the destination takes <c>GetObjectBuilder</c> of the live
    /// entity after the spawn), so both sides digest exactly the same view.
    /// Shared verbatim by Destination and Fence.
    /// </summary>
    public static class CharacterReader
    {
        public static List<CharacterFingerprint.Item> Items(MyObjectBuilder_Character builder)
        {
            var items = new List<CharacterFingerprint.Item>();
            var inventory = builder == null ? null : builder.Inventory;
            if (inventory == null || inventory.Items == null)
            {
                return items;
            }

            foreach (var item in inventory.Items)
            {
                if (item == null || item.PhysicalContent == null)
                {
                    continue;
                }

                items.Add(new CharacterFingerprint.Item
                {
                    Type = item.PhysicalContent.TypeId.ToString(),
                    Subtype = item.PhysicalContent.SubtypeName,
                    Raw = item.Amount.RawValue
                });
            }

            return items;
        }

        public static CharacterFingerprint.Result Fingerprint(MyObjectBuilder_Character builder, string ownerKey)
        {
            return CharacterFingerprint.Compute(ownerKey, Items(builder));
        }
    }
}

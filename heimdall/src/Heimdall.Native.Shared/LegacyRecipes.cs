using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;

namespace Heimdall.Native.Shared
{
    /// <summary>
    /// The pre-library recipes, reproduced over the same shape so L1 can report
    /// old and new digests side by side while it migrates Destination, Fence and
    /// Spawn. Do not use them for new decisions; they are version 0.
    /// </summary>
    public static class LegacyRecipes
    {
        /// <summary>
        /// Destination (StructureHash), Probe (StructureHash/BuilderHash) and Spawn
        /// (StructureHash) all use this: "Size|static" then sorted
        /// "minX,minY,minZ|subtype|forward,up", joined with '\n', SHA-256.
        /// Subtype only, so two types that share a subtype (or an empty one) collide.
        /// </summary>
        public static string SharedStructureV0(GridShape grid)
        {
            if (grid == null) throw new ArgumentNullException("grid");
            string header = (grid.GridSize ?? "?") + "|" + (grid.IsStatic ? "1" : "0");
            var lines = new List<string>(grid.Blocks.Count);
            foreach (BlockShape block in grid.Blocks)
            {
                if (block == null) continue;
                lines.Add(I(block.MinX) + "," + I(block.MinY) + "," + I(block.MinZ) + "|" +
                          (block.SubtypeId ?? "?") + "|" + I(block.Forward) + "," + I(block.Up));
            }

            lines.Sort(StringComparer.Ordinal);
            return GridFingerprint.Sha256Hex(new UTF8Encoding(false).GetBytes(header + "\n" + string.Join("\n", lines.ToArray())));
        }

        /// <summary>
        /// Fence (StructureHash): block count line, then sorted "subtype|minX,minY,minZ",
        /// each followed by '\n'. No size, static flag or orientation.
        /// </summary>
        public static string FenceStructureV0(GridShape grid)
        {
            if (grid == null) throw new ArgumentNullException("grid");
            var lines = new List<string>(grid.Blocks.Count);
            foreach (BlockShape block in grid.Blocks)
            {
                if (block == null) continue;
                lines.Add((block.SubtypeId ?? "?") + "|" + I(block.MinX) + "," + I(block.MinY) + "," + I(block.MinZ));
            }

            lines.Sort(StringComparer.Ordinal);
            var text = new StringBuilder();
            text.Append(I(lines.Count)).Append('\n');
            foreach (string line in lines) text.Append(line).Append('\n');
            return GridFingerprint.Sha256Hex(new UTF8Encoding(false).GetBytes(text.ToString()));
        }

        private static string I(int value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }
    }
}

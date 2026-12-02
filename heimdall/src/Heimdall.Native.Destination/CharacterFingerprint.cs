using System;
using System.Collections.Generic;
using System.Globalization;
using System.Security.Cryptography;
using System.Text;

namespace Heimdall.Native.Destination
{
    /// <summary>
    /// F2: the structure digest of a parked character, shared by source and
    /// destination. It covers who the character is (the world-independent
    /// owner key, <c>steam:&lt;id&gt;</c>) and what it carries: the summed
    /// amount of every item type and subtype in its inventory. Pure, no
    /// engine types: <see cref="CharacterReader"/> turns a builder into lines.
    ///
    /// Amounts are summed per type and subtype because the engine may merge or
    /// split stacks when it rebuilds an inventory; slot order and item ids are
    /// not part of the digest. Known gap: per-item state such as a gas
    /// bottle's fill level or a tool's durability is not covered yet.
    ///
    /// Canonical text: the scheme line, <c>owner=&lt;key&gt;</c>, then one
    /// <c>type|subtype|raw</c> line per distinct item, ordinal-sorted, each
    /// ending in a newline. The digest is lowercase SHA-256 hex of its UTF-8.
    /// </summary>
    public static class CharacterFingerprint
    {
        public const string Scheme = "heimdall.character.inventory/1";

        public sealed class Item
        {
            public string Type;
            public string Subtype;

            /// <summary>The engine's MyFixedPoint.RawValue (amount times 1,000,000).</summary>
            public long Raw;
        }

        public sealed class Result
        {
            public string Digest;
            public string Canonical;
            public int Lines;
            public long TotalRaw;
        }

        public static Result Compute(string ownerKey, IEnumerable<Item> items)
        {
            var sums = new SortedDictionary<string, long>(StringComparer.Ordinal);
            long total = 0;
            if (items != null)
            {
                foreach (var item in items)
                {
                    if (item == null || item.Raw <= 0)
                    {
                        continue;
                    }

                    var key = Clean(item.Type) + "|" + Clean(item.Subtype);
                    long current;
                    sums.TryGetValue(key, out current);
                    sums[key] = checked(current + item.Raw);
                    total = checked(total + item.Raw);
                }
            }

            var text = new StringBuilder();
            text.Append(Scheme).Append('\n');
            text.Append("owner=").Append(Clean(ownerKey)).Append('\n');
            foreach (var pair in sums)
            {
                text.Append(pair.Key).Append('|').Append(pair.Value.ToString(CultureInfo.InvariantCulture)).Append('\n');
            }

            var canonical = text.ToString();
            using (var sha = SHA256.Create())
            {
                var hash = sha.ComputeHash(new UTF8Encoding(false).GetBytes(canonical));
                var hex = new StringBuilder(64);
                foreach (var b in hash)
                {
                    hex.Append(b.ToString("x2", CultureInfo.InvariantCulture));
                }

                return new Result { Digest = hex.ToString(), Canonical = canonical, Lines = sums.Count, TotalRaw = total };
            }
        }

        /// <summary>Field text never contains the separators.</summary>
        private static string Clean(string value)
        {
            return (value ?? string.Empty).Replace("|", "_").Replace("\n", "_").Replace("\r", "_");
        }
    }
}

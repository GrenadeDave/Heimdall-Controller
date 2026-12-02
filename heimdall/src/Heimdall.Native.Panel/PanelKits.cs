using System;
using System.Collections;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.Globalization;
using System.IO;
using System.Text;

namespace Heimdall.Native.Panel
{
    // L7-04: the engine-free half of the Kits page. L5's Commands owns the
    // catalog, claims, prices, cooldowns and seasons (COMMANDS.md section 17);
    // the panel only turns its snapshot into rows and its icons into pixels.
    // C# 5.

    /// <summary>One kit tile, read from L5's snapshot (heimdall.kits.v1.catalog).</summary>
    public sealed class KitTileRow
    {
        public string Id = string.Empty;
        public long Revision;
        public string Title = string.Empty;
        public string Summary = string.Empty;
        public long Price;
        /// <summary>available, unaffordable, coming-soon, cooldown, claimed, locked or pending.</summary>
        public string State = string.Empty;
        public long NextClaimAtUnixMs;
        /// <summary>none, coming-soon, open or grace.</summary>
        public string Season = "none";
        public long OpensAtUnixMs;
        public long ClosesAtUnixMs;
        public long ClaimableUntilUnixMs;
        public bool HasIcon;
        public string FirstItem = string.Empty;
        public string Items = string.Empty;
        public int ItemCount;
        /// <summary>"once", or the repeat seconds.</summary>
        public string Cooldown = string.Empty;
        public string RequiredRank = "player";
    }

    public sealed class KitSnapshot
    {
        public string State = "unavailable";
        public long Revision;
        public long NowUnixMs;
        /// <summary>-1 when the node could not read the balance.</summary>
        public long Balance = -1;
        public string Rank = string.Empty;
        public readonly List<KitTileRow> Tiles = new List<KitTileRow>();
    }

    /// <summary>
    /// The Kits page table: one row per tile, in L5's order. Times stay as the
    /// Controller's Unix ms with the snapshot's "now", so the client counts down
    /// from the server's clock, not its own.
    /// </summary>
    public static class KitsView
    {
        public static readonly string[] Header =
        {
            "id", "revision", "title", "summary", "price", "state", "nextClaimAtUnixMs", "season", "opensAtUnixMs",
            "closesAtUnixMs", "claimableUntilUnixMs", "hasIcon", "firstItem", "items", "cooldown", "requiredRank"
        };

        public const int Columns = 16;
        public const int MaxTiles = 40;
        public const int CooldownSeconds = 2;
        public const string CatalogSlot = "heimdall.kits.v1.catalog";
        public const string ThumbSlot = "heimdall.kits.v1.thumb";

        public static KitSnapshot Read(IDictionary<string, object> data)
        {
            var snapshot = new KitSnapshot();
            if (data == null)
            {
                return snapshot;
            }

            snapshot.State = Text(data, "state");
            snapshot.Revision = Long(data, "revision", 0);
            snapshot.NowUnixMs = Long(data, "nowUnixMs", 0);
            object balance;
            snapshot.Balance = data.TryGetValue("balance", out balance) && balance != null ? Number(balance, -1) : -1;
            snapshot.Rank = Text(data, "rank");
            object kits;
            if (!data.TryGetValue("kits", out kits) || !(kits is IEnumerable) || kits is string)
            {
                return snapshot;
            }

            foreach (var item in (IEnumerable)kits)
            {
                var tile = item as IDictionary<string, object>;
                if (tile == null || snapshot.Tiles.Count >= MaxTiles)
                {
                    continue;
                }

                var row = new KitTileRow
                {
                    Id = Text(tile, "id"),
                    Revision = Long(tile, "revision", 0),
                    Title = Text(tile, "title"),
                    Summary = Text(tile, "summary"),
                    Price = Long(tile, "price", 0),
                    State = Text(tile, "state"),
                    NextClaimAtUnixMs = Long(tile, "nextClaimAtUnixMs", 0),
                    HasIcon = Flag(tile, "hasIcon"),
                    RequiredRank = Text(tile, "requiredRank").Length > 0 ? Text(tile, "requiredRank") : "player"
                };
                if (row.Id.Length == 0)
                {
                    continue;
                }

                object season;
                var seasonData = tile.TryGetValue("season", out season) ? season as IDictionary<string, object> : null;
                if (seasonData != null)
                {
                    row.Season = Text(seasonData, "state");
                    row.OpensAtUnixMs = Long(seasonData, "opensAtUnixMs", 0);
                    row.ClosesAtUnixMs = Long(seasonData, "closesAtUnixMs", 0);
                    row.ClaimableUntilUnixMs = Long(seasonData, "claimableUntilUnixMs", 0);
                }

                object cooldown;
                var cooldownData = tile.TryGetValue("cooldown", out cooldown) ? cooldown as IDictionary<string, object> : null;
                if (cooldownData != null)
                {
                    row.Cooldown = Text(cooldownData, "mode") == "once" ? "once" : Long(cooldownData, "seconds", 0).ToString(CultureInfo.InvariantCulture);
                }

                object items;
                if (tile.TryGetValue("items", out items) && items is IEnumerable && !(items is string))
                {
                    var text = new StringBuilder();
                    foreach (var stack in (IEnumerable)items)
                    {
                        var entry = stack as IDictionary<string, object>;
                        if (entry == null)
                        {
                            continue;
                        }

                        var name = Text(entry, "item");
                        if (row.ItemCount == 0)
                        {
                            row.FirstItem = name;
                        }

                        row.ItemCount++;
                        if (text.Length < 160)
                        {
                            text.Append(text.Length > 0 ? ", " : string.Empty).Append(Long(entry, "amount", 0).ToString("N0", CultureInfo.InvariantCulture)).Append(' ').Append(ItemName(name));
                        }
                    }

                    row.Items = text.ToString();
                }

                snapshot.Tiles.Add(row);
            }

            return snapshot;
        }

        public static string Meta(KitSnapshot snapshot)
        {
            return "kitsState=" + Safe(snapshot.State) + ";revision=" + N(snapshot.Revision) + ";nowUnixMs=" + N(snapshot.NowUnixMs)
                + ";balance=" + N(snapshot.Balance) + ";rank=" + Safe(snapshot.Rank) + ";tiles=" + snapshot.Tiles.Count.ToString(CultureInfo.InvariantCulture);
        }

        public static string[] Cells(KitSnapshot snapshot)
        {
            var cells = new List<string>();
            foreach (var t in snapshot.Tiles)
            {
                cells.Add(t.Id);
                cells.Add(N(t.Revision));
                cells.Add(GridTable.Clean(t.Title, 48));
                cells.Add(GridTable.Clean(t.Summary, 200));
                cells.Add(N(t.Price));
                cells.Add(t.State);
                cells.Add(N(t.NextClaimAtUnixMs));
                cells.Add(t.Season);
                cells.Add(N(t.OpensAtUnixMs));
                cells.Add(N(t.ClosesAtUnixMs));
                cells.Add(N(t.ClaimableUntilUnixMs));
                cells.Add(t.HasIcon ? "1" : "0");
                cells.Add(GridTable.Clean(t.FirstItem, 96));
                cells.Add(GridTable.Clean(t.Items, 200));
                cells.Add(t.Cooldown);
                cells.Add(t.RequiredRank);
            }

            return cells.ToArray();
        }

        public static string ChatText(KitSnapshot snapshot)
        {
            if (snapshot.State == "loading")
            {
                return "Your kits are loading; ask again in a few seconds.";
            }

            if (snapshot.Tiles.Count == 0)
            {
                return "There are no kits for you on this server.";
            }

            var text = new StringBuilder("Kits:");
            foreach (var t in snapshot.Tiles)
            {
                text.Append("\n  ").Append(t.Id).Append("  ").Append(GridTable.Clean(t.Title, 40)).Append("  ").Append(Price(t.Price)).Append("  ").Append(t.State);
            }

            return text.Append("\nClaim one with !kits claim <id>.").ToString();
        }

        /// <summary>L5's kit ID rule: [a-z][a-z0-9-]{0,31}.</summary>
        public static bool KitId(string id)
        {
            if (string.IsNullOrEmpty(id) || id.Length > 32 || id[0] < 'a' || id[0] > 'z')
            {
                return false;
            }

            foreach (var c in id)
            {
                if (!(c >= 'a' && c <= 'z') && !(c >= '0' && c <= '9') && c != '-')
                {
                    return false;
                }
            }

            return true;
        }

        /// <summary>"Free", or "5,000 SC" (Space Credits).</summary>
        public static string Price(long credits)
        {
            return credits <= 0 ? "Free" : credits.ToString("N0", CultureInfo.InvariantCulture) + " SC";
        }

        /// <summary>"Ingot/Iron" reads "Iron ingot"; "Component/SteelPlate" reads "SteelPlate".</summary>
        public static string ItemName(string item)
        {
            if (string.IsNullOrEmpty(item))
            {
                return string.Empty;
            }

            var slash = item.IndexOf('/');
            if (slash < 0)
            {
                return item;
            }

            var type = item.Substring(0, slash);
            var subtype = item.Substring(slash + 1);
            return type == "Ingot" || type == "Ore" ? subtype + " " + type.ToLowerInvariant() : subtype;
        }

        private static string Safe(string text)
        {
            return HeimdallClient.HeimdallPanelMessage.MetaValue(GridTable.Clean(text, 32));
        }

        private static string N(long value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }

        private static string Text(IDictionary<string, object> data, string key)
        {
            object value;
            return data.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
        }

        private static bool Flag(IDictionary<string, object> data, string key)
        {
            object value;
            return data.TryGetValue(key, out value) && value is bool && (bool)value;
        }

        private static long Long(IDictionary<string, object> data, string key, long fallback)
        {
            object value;
            return data.TryGetValue(key, out value) && value != null ? Number(value, fallback) : fallback;
        }

        private static long Number(object value, long fallback)
        {
            try
            {
                return Convert.ToInt64(value, CultureInfo.InvariantCulture);
            }
            catch (Exception)
            {
                return fallback;
            }
        }
    }

    /// <summary>
    /// Kit pictures. A mod screen can draw only materials the game knows, never a
    /// PNG made at runtime, so the server decodes L5's kit icon (a PNG of at most
    /// 64x64 and 16 KiB) and sends it as a small grid of colours the client draws
    /// as rectangles: <see cref="Size"/> x <see cref="Size"/>, one cell per row of
    /// hex "rrggbbaa" pixels (192 characters, well under the 4096-byte field cap).
    /// </summary>
    public static class KitIcon
    {
        public const int Size = 24;
        public const int MaxPngBytes = 16 * 1024;
        public const int MaxSide = 64;

        /// <summary>Null when the bytes are not a PNG within L5's limits.</summary>
        public static string[] FromPng(byte[] png)
        {
            if (png == null || png.Length < 8 || png.Length > MaxPngBytes || png[0] != 0x89 || png[1] != 0x50 || png[2] != 0x4E || png[3] != 0x47)
            {
                return null;
            }

            try
            {
                using (var stream = new MemoryStream(png, false))
                using (var image = Image.FromStream(stream, false, true))
                {
                    if (image.Width < 1 || image.Height < 1 || image.Width > MaxSide || image.Height > MaxSide)
                    {
                        return null;
                    }

                    using (var bitmap = new Bitmap(image))
                    {
                        var argb = new int[bitmap.Width * bitmap.Height];
                        for (var y = 0; y < bitmap.Height; y++)
                        {
                            for (var x = 0; x < bitmap.Width; x++)
                            {
                                argb[y * bitmap.Width + x] = bitmap.GetPixel(x, y).ToArgb();
                            }
                        }

                        return Rows(argb, bitmap.Width, bitmap.Height);
                    }
                }
            }
            catch (Exception)
            {
                return null;
            }
        }

        /// <summary>Area-average the picture onto Size x Size, keeping its aspect (letterboxed, transparent).</summary>
        public static string[] Rows(int[] argb, int width, int height)
        {
            var scale = Math.Max(width, height) / (double)Size;
            var drawnWidth = width / scale;
            var drawnHeight = height / scale;
            var offsetX = (Size - drawnWidth) / 2;
            var offsetY = (Size - drawnHeight) / 2;
            var rows = new string[Size];
            for (var ty = 0; ty < Size; ty++)
            {
                var line = new StringBuilder(Size * 8);
                for (var tx = 0; tx < Size; tx++)
                {
                    double r = 0, g = 0, b = 0, a = 0, n = 0;
                    var x0 = (tx - offsetX) * scale;
                    var y0 = (ty - offsetY) * scale;
                    for (var sy = (int)Math.Floor(y0); sy < (int)Math.Ceiling(y0 + scale); sy++)
                    {
                        for (var sx = (int)Math.Floor(x0); sx < (int)Math.Ceiling(x0 + scale); sx++)
                        {
                            n++;
                            if (sx < 0 || sy < 0 || sx >= width || sy >= height)
                            {
                                continue;
                            }

                            var p = argb[sy * width + sx];
                            var pa = ((p >> 24) & 0xFF) / 255.0;
                            r += ((p >> 16) & 0xFF) * pa;
                            g += ((p >> 8) & 0xFF) * pa;
                            b += (p & 0xFF) * pa;
                            a += pa;
                        }
                    }

                    var alpha = n > 0 ? a / n : 0;
                    var cr = a > 0 ? r / a : 0;
                    var cg = a > 0 ? g / a : 0;
                    var cb = a > 0 ? b / a : 0;
                    line.Append(Byte(cr)).Append(Byte(cg)).Append(Byte(cb)).Append(Byte(alpha * 255));
                }

                rows[ty] = line.ToString();
            }

            return rows;
        }

        private static string Byte(double value)
        {
            var v = (int)Math.Round(value);
            return (v < 0 ? 0 : v > 255 ? 255 : v).ToString("x2", CultureInfo.InvariantCulture);
        }
    }
}

using System;
using System.Collections.Generic;
using System.Text;

namespace HeimdallClient
{
    /// <summary>
    /// The player panel's wire (lane L7). Shared, byte for byte, by the client
    /// mod and the server plugin Heimdall.Native.Panel, which compiles this same
    /// file. No game types and no reflection, so it runs inside the mod script
    /// whitelist and in offline tests. C# 6 at most (mod script compiler).
    ///
    /// Frame (version 1), little-endian:
    ///   0..3   'H' 'R' 'M' 'P'
    ///   4      version = 1
    ///   5      kind: 1 request (client to server), 2 response (server to client)
    ///   6..9   sequence, uint32: the client numbers its requests 1, 2, 3...;
    ///          a response carries the sequence of the request it answers
    ///   10..11 field count n, uint16
    ///   then n fields: uint16 byte length, then that many UTF-8 bytes
    /// The frame must be consumed exactly. Anything else is refused.
    ///
    /// Request fields: op, then up to 16 arguments. No control characters.
    /// Response fields: op, status, text, meta, column count C, then the
    /// cells of the table row by row (a multiple of C). Text may hold line
    /// breaks; no other control characters anywhere.
    ///
    /// The server decides everything. A client request is only a wish: the
    /// server checks rank, ownership, cooldown and target when it runs it.
    /// </summary>
    public static class HeimdallPanelMessage
    {
        /// <summary>Secure message channel. The move message uses 18514.</summary>
        public const ushort Channel = 18515;
        public const byte Version = 1;
        public const byte KindRequest = 1;
        public const byte KindResponse = 2;
        public const int HeaderLength = 12;
        public const int MaxRequestBytes = 2048;
        public const int MaxResponseBytes = 60000;
        public const int MaxRequestArgs = 16;
        public const int MaxFieldBytes = 4096;
        public const int MaxResponseFields = 4096;
        public const int MaxColumns = 16;

        public const string OpGrids = "grids.list";
        public const string OpPing = "grids.ping";
        public const string OpProfile = "grids.profile";
        public const string OpFix = "grids.fix";
        public const string OpKeep = "grids.keep";
        public const string OpLimits = "limits.show";
        public const string OpSpawnInfo = "teleport.info";
        public const string OpSpawn = "teleport.spawn";
        public const string OpFaction = "faction.show";
        public const string OpRules = "rules.show";
        public const string OpMotd = "rules.motd";
        public const string OpBackups = "backups.list";
        public const string OpRestore = "backups.restore";
        public const string OpKits = "kits.show";
        public const string OpKitIcon = "kits.icon";
        public const string OpKitClaim = "kits.claim";
        /// <summary>L7-06: the arcade wallet and games list (read-only; the server's HEIMDALL_PANEL_GAMES switch).</summary>
        public const string OpGames = "games.show";
        /// <summary>0.2.0: the Welcome page (message of the day and rules); "join" once after spawning also says whether to open the panel.</summary>
        public const string OpWelcome = "welcome.show";
        /// <summary>0.2.0: "done" (tour skipped or finished) or "never" (Don't show again).</summary>
        public const string OpTour = "welcome.tour";
        public const string OpAdminPlayers = "admin.players";
        public const string OpAdminGrids = "admin.grids";
        public const string OpAdminInspect = "admin.inspect";
        public const string OpAdminGoto = "admin.goto";
        /// <summary>L7-13: what this player's rank may run (L5-19's heimdall.staff.v1.caps); no args. Answered by the plugin, no audit row.</summary>
        public const string OpStaffCaps = "staff.caps";
        /// <summary>L7-13: run one staff command (heimdall.staff.v1.run): command, confirmed 0|1, then name, value pairs.</summary>
        public const string OpStaffRun = "staff.run";
        /// <summary>L7-13: "Search all items" for give (heimdall.staff.v1.items): the typed text.</summary>
        public const string OpStaffItems = "staff.items";
        /// <summary>
        /// L7-14: one turn-based arcade command from a game's play view: name, then its chat arguments
        /// ("hit"; "blackjack", "50"). Runs as L8's ext.arcade.&lt;name&gt; through Commands' invoke (ranks, cooldown, audit).
        /// </summary>
        public const string OpGamesCmd = "games.cmd";
        /// <summary>L7-14: start a real-time run (snake, tower_drop, uranium_rush); the answer's meta has run, seed, rules, maxTicks.</summary>
        public const string OpGamesStart = "games.start";
        /// <summary>L7-14: one part of a run's input log: run, part, parts, chunk (at most 1,900 characters).</summary>
        public const string OpGamesLog = "games.log";
        /// <summary>L7-14: finish a run whose log has arrived; the arcade replays it and answers state, score, best, flags.</summary>
        public const string OpGamesFinish = "games.finish";

        /// <summary>
        /// How long a client waits for an answer. A fix takes a verified backup first, so it waits longer.
        /// A staff run waits past Commands' broker deadline (330 s): save and grids.delete (it archives first) can take minutes.
        /// </summary>
        public static int AnswerMs(string op)
        {
            return op == OpFix ? 150000 : op == OpStaffRun ? 340000 : 20000;
        }

        public const string StatusOk = "ok";

        private static readonly UTF8Encoding Utf8 = new UTF8Encoding(false, true);

        public static byte[] EncodeRequest(uint sequence, string op, string[] args)
        {
            var fields = new List<string>();
            fields.Add(op);
            if (args != null)
            {
                fields.AddRange(args);
            }

            if (!ValidOp(op) || fields.Count - 1 > MaxRequestArgs)
            {
                throw new ArgumentException("bad request");
            }

            foreach (var field in fields)
            {
                if (HasControl(field, false))
                {
                    throw new ArgumentException("control characters");
                }
            }

            var bytes = Frame(KindRequest, sequence, fields);
            if (bytes == null || bytes.Length > MaxRequestBytes)
            {
                throw new ArgumentException("request too large");
            }

            return bytes;
        }

        public static bool TryDecodeRequest(byte[] data, out uint sequence, out string op, out string[] args)
        {
            op = null;
            args = null;
            sequence = 0;
            byte kind;
            List<string> fields;
            if (data == null || data.Length > MaxRequestBytes || !TryFrame(data, out kind, out sequence, out fields)
                || kind != KindRequest || fields.Count < 1 || fields.Count - 1 > MaxRequestArgs || !ValidOp(fields[0]))
            {
                return false;
            }

            foreach (var field in fields)
            {
                if (HasControl(field, false))
                {
                    return false;
                }
            }

            op = fields[0];
            args = fields.GetRange(1, fields.Count - 1).ToArray();
            return true;
        }

        /// <summary>
        /// Null when it does not fit: the caller sends a short error instead.
        /// Cells beyond what fits are never silently cut; the server pages.
        /// </summary>
        public static byte[] EncodeResponse(uint sequence, PanelResponse response)
        {
            if (response == null || !ValidOp(response.Op) || response.Columns < 0 || response.Columns > MaxColumns)
            {
                return null;
            }

            var cells = response.Cells ?? new string[0];
            if ((response.Columns == 0 && cells.Length != 0) || (response.Columns > 0 && cells.Length % response.Columns != 0))
            {
                return null;
            }

            var fields = new List<string>(5 + cells.Length);
            fields.Add(response.Op);
            fields.Add(response.Status ?? string.Empty);
            fields.Add(response.Text ?? string.Empty);
            fields.Add(response.Meta ?? string.Empty);
            fields.Add(response.Columns.ToString(System.Globalization.CultureInfo.InvariantCulture));
            fields.AddRange(cells);
            if (fields.Count > MaxResponseFields)
            {
                return null;
            }

            for (var i = 0; i < fields.Count; i++)
            {
                if (fields[i] == null || HasControl(fields[i], i == 2))
                {
                    return null;
                }
            }

            var bytes = Frame(KindResponse, sequence, fields);
            return bytes != null && bytes.Length <= MaxResponseBytes ? bytes : null;
        }

        public static bool TryDecodeResponse(byte[] data, out uint sequence, out PanelResponse response)
        {
            response = null;
            sequence = 0;
            byte kind;
            List<string> fields;
            if (data == null || data.Length > MaxResponseBytes || !TryFrame(data, out kind, out sequence, out fields)
                || kind != KindResponse || fields.Count < 5 || !ValidOp(fields[0]))
            {
                return false;
            }

            int columns;
            if (!int.TryParse(fields[4], System.Globalization.NumberStyles.None, System.Globalization.CultureInfo.InvariantCulture, out columns)
                || columns < 0 || columns > MaxColumns)
            {
                return false;
            }

            var count = fields.Count - 5;
            if ((columns == 0 && count != 0) || (columns > 0 && count % columns != 0))
            {
                return false;
            }

            for (var i = 0; i < fields.Count; i++)
            {
                if (HasControl(fields[i], i == 2))
                {
                    return false;
                }
            }

            response = new PanelResponse
            {
                Op = fields[0],
                Status = fields[1],
                Text = fields[2],
                Meta = fields[3],
                Columns = columns,
                Cells = fields.GetRange(5, count).ToArray()
            };
            return true;
        }

        /// <summary><c>[a-z][a-z0-9.-]{0,31}</c>.</summary>
        public static bool ValidOp(string op)
        {
            if (string.IsNullOrEmpty(op) || op.Length > 32 || op[0] < 'a' || op[0] > 'z')
            {
                return false;
            }

            foreach (var c in op)
            {
                if (!((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '.' || c == '-'))
                {
                    return false;
                }
            }

            return true;
        }

        /// <summary>Meta is <c>key=value;key=value</c>; keys and values never hold ';' or '='.</summary>
        public static Dictionary<string, string> ParseMeta(string meta)
        {
            var result = new Dictionary<string, string>();
            if (string.IsNullOrEmpty(meta))
            {
                return result;
            }

            foreach (var part in meta.Split(';'))
            {
                var equals = part.IndexOf('=');
                if (equals > 0)
                {
                    result[part.Substring(0, equals)] = part.Substring(equals + 1);
                }
            }

            return result;
        }

        /// <summary>A meta value with ';' and '=' replaced, so it cannot break the format.</summary>
        public static string MetaValue(string value)
        {
            return (value ?? string.Empty).Replace(';', ',').Replace('=', ':');
        }

        private static bool HasControl(string text, bool allowNewline)
        {
            if (text == null)
            {
                return true;
            }

            foreach (var c in text)
            {
                if (c == '\n' && allowNewline)
                {
                    continue;
                }

                // Control characters, and bidi or zero-width characters that could fake text.
                if (c < 0x20 || c == 0x7F || (c >= 0x80 && c <= 0x9F) || (c >= 0x200B && c <= 0x200F)
                    || (c >= 0x202A && c <= 0x202E) || (c >= 0x2066 && c <= 0x2069) || c == 0xFEFF || c == 0x061C)
                {
                    return true;
                }
            }

            return false;
        }

        private static byte[] Frame(byte kind, uint sequence, List<string> fields)
        {
            if (fields.Count > ushort.MaxValue)
            {
                return null;
            }

            var encoded = new List<byte[]>(fields.Count);
            var total = HeaderLength;
            foreach (var field in fields)
            {
                var bytes = Utf8.GetBytes(field ?? string.Empty);
                if (bytes.Length > MaxFieldBytes)
                {
                    return null;
                }

                encoded.Add(bytes);
                total += 2 + bytes.Length;
            }

            var frame = new byte[total];
            frame[0] = (byte)'H';
            frame[1] = (byte)'R';
            frame[2] = (byte)'M';
            frame[3] = (byte)'P';
            frame[4] = Version;
            frame[5] = kind;
            frame[6] = (byte)(sequence & 0xFF);
            frame[7] = (byte)((sequence >> 8) & 0xFF);
            frame[8] = (byte)((sequence >> 16) & 0xFF);
            frame[9] = (byte)((sequence >> 24) & 0xFF);
            frame[10] = (byte)(fields.Count & 0xFF);
            frame[11] = (byte)((fields.Count >> 8) & 0xFF);
            var at = HeaderLength;
            foreach (var bytes in encoded)
            {
                frame[at] = (byte)(bytes.Length & 0xFF);
                frame[at + 1] = (byte)((bytes.Length >> 8) & 0xFF);
                Array.Copy(bytes, 0, frame, at + 2, bytes.Length);
                at += 2 + bytes.Length;
            }

            return frame;
        }

        private static bool TryFrame(byte[] data, out byte kind, out uint sequence, out List<string> fields)
        {
            kind = 0;
            sequence = 0;
            fields = null;
            if (data == null || data.Length < HeaderLength || data[0] != 'H' || data[1] != 'R' || data[2] != 'M' || data[3] != 'P'
                || data[4] != Version)
            {
                return false;
            }

            kind = data[5];
            sequence = (uint)data[6] | ((uint)data[7] << 8) | ((uint)data[8] << 16) | ((uint)data[9] << 24);
            var count = data[10] | (data[11] << 8);
            var list = new List<string>(Math.Min(count, 64));
            var at = HeaderLength;
            for (var i = 0; i < count; i++)
            {
                if (at + 2 > data.Length)
                {
                    return false;
                }

                var length = data[at] | (data[at + 1] << 8);
                at += 2;
                if (length > MaxFieldBytes || at + length > data.Length)
                {
                    return false;
                }

                try
                {
                    list.Add(Utf8.GetString(data, at, length));
                }
                catch (ArgumentException)
                {
                    // Invalid UTF-8 (DecoderFallbackException derives from it).
                    return false;
                }

                at += length;
            }

            if (at != data.Length)
            {
                return false;
            }

            fields = list;
            return true;
        }
    }

    /// <summary>One server answer. Cells are row-major, <see cref="Columns"/> per row.</summary>
    public sealed class PanelResponse
    {
        public string Op;
        public string Status;
        public string Text;
        public string Meta;
        public int Columns;
        public string[] Cells;

        public int Rows
        {
            get { return Columns <= 0 || Cells == null ? 0 : Cells.Length / Columns; }
        }

        public string Cell(int row, int column)
        {
            var index = row * Columns + column;
            return Cells != null && column >= 0 && column < Columns && index >= 0 && index < Cells.Length ? Cells[index] : string.Empty;
        }
    }
}

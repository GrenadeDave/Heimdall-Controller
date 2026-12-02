using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using HeimdallClient;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// L7-14: the real-time games on the panel's own screen (Snake, Tower Drop,
    /// Uranium Rush), on L8's slot heimdall.arcade.v1.games. games.start asks
    /// for a run (L8's run.start: a seed the client plays from), games.log sends
    /// the input log in chunks (a request holds 2 KB, a log up to 32 KB), and
    /// games.finish hands the whole log to L8's run.finish, which replays it on
    /// the Controller and scores it there: the client's score is never taken.
    /// Engine-free, C# 5.
    /// </summary>
    public static class RunWire
    {
        public const string GamesSlot = "heimdall.arcade.v1.games";
        public const int ChunkChars = 1900;
        public const int MaxLogChars = 32 * 1024;
        public const int MaxParts = (MaxLogChars + ChunkChars - 1) / ChunkChars;

        public static bool RealTime(string game)
        {
            return game == "snake" || game == "tower_drop" || game == "uranium_rush";
        }

        /// <summary>A run id from L8: letters, digits, '-' and '_', 1 to 64.</summary>
        public static bool ValidRun(string run)
        {
            if (string.IsNullOrEmpty(run) || run.Length > 64)
            {
                return false;
            }

            foreach (var c in run)
            {
                if (!(c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9' || c == '-' || c == '_'))
                {
                    return false;
                }
            }

            return true;
        }

        /// <summary>A fresh request id for run.start (32 hex), so a retried start never issues twice.</summary>
        public static string RequestId()
        {
            return Guid.NewGuid().ToString("N");
        }

        /// <summary>L8's run.start answer as the games.start answer: meta run, seed, rules, maxTicks, issuedAtUnixMs.</summary>
        public static PanelResponse Started(string game, IDictionary<string, object> answer)
        {
            var data = Data(answer);
            if (answer == null || !Flag(answer, "ok") || data == null)
            {
                return Failed(HeimdallPanelMessage.OpGamesStart, answer, "The arcade could not start a run right now.");
            }

            var run = Text(data, "run");
            var seed = Text(data, "seed");
            if (!ValidRun(run) || seed.Length != 64)
            {
                return new PanelResponse { Op = HeimdallPanelMessage.OpGamesStart, Status = "failed", Text = "The arcade's answer was not a run the panel can play.", Meta = "reason=bad-run" };
            }

            return new PanelResponse
            {
                Op = HeimdallPanelMessage.OpGamesStart,
                Status = HeimdallPanelMessage.StatusOk,
                Text = string.Empty,
                Meta = "game=" + HeimdallPanelMessage.MetaValue(game) + ";run=" + run + ";seed=" + HeimdallPanelMessage.MetaValue(GridTable.Clean(seed, 64))
                    + ";rules=" + HeimdallPanelMessage.MetaValue(GridTable.Clean(Text(data, "rulesVersion"), 32)) + ";maxTicks=" + Number(data, "maxTicks")
                    + ";issuedAtUnixMs=" + Number(data, "issuedAtUnixMs"),
                Columns = 0,
                Cells = new string[0]
            };
        }

        /// <summary>L8's run.finish answer: state verified|refused, reason, score, ticks, best, flags, counted.</summary>
        public static PanelResponse Finished(IDictionary<string, object> answer)
        {
            var data = Data(answer);
            if (answer == null || data == null || !Flag(answer, "ok") && Text(data, "state").Length == 0)
            {
                return Failed(HeimdallPanelMessage.OpGamesFinish, answer, "The arcade could not score that run right now.");
            }

            var flags = new List<string>();
            object value;
            if (data.TryGetValue("flags", out value) && value is IEnumerable && !(value is string))
            {
                foreach (var flag in (IEnumerable)value)
                {
                    var word = GridTable.Clean(Convert.ToString(flag, CultureInfo.InvariantCulture), 24);
                    if (word.Length > 0 && flags.Count < 8)
                    {
                        flags.Add(HeimdallPanelMessage.MetaValue(word).Replace(',', ' '));
                    }
                }
            }

            return new PanelResponse
            {
                Op = HeimdallPanelMessage.OpGamesFinish,
                Status = HeimdallPanelMessage.StatusOk,
                Text = GridTable.Clean(Text(answer, "text"), 300),
                Meta = "state=" + HeimdallPanelMessage.MetaValue(GridTable.Clean(Text(data, "state"), 16)) + ";reason=" + HeimdallPanelMessage.MetaValue(GridTable.Clean(Text(data, "reason"), 32))
                    + ";score=" + Number(data, "score") + ";ticks=" + Number(data, "ticks") + ";best=" + Number(data, "best")
                    + ";flags=" + string.Join(",", flags.ToArray()) + ";counted=" + (Flag(data, "counted") ? "1" : "0")
                    + ";game=" + HeimdallPanelMessage.MetaValue(GridTable.Clean(Text(data, "game"), 24)),
                Columns = 0,
                Cells = new string[0]
            };
        }

        private static PanelResponse Failed(string op, IDictionary<string, object> answer, string fallback)
        {
            var text = answer == null ? string.Empty : GridTable.Clean(Text(answer, "text"), 300);
            var code = answer == null ? "no-answer" : GridTable.Clean(Text(answer, "code"), 32);
            return new PanelResponse { Op = op, Status = "failed", Text = text.Length > 0 ? text : fallback, Meta = "reason=" + HeimdallPanelMessage.MetaValue(code.Length > 0 ? code : "failed") };
        }

        private static IDictionary<string, object> Data(IDictionary<string, object> answer)
        {
            object value;
            return answer != null && answer.TryGetValue("data", out value) ? value as IDictionary<string, object> : null;
        }

        private static bool Flag(IDictionary<string, object> map, string key)
        {
            object value;
            return map.TryGetValue(key, out value) && value is bool && (bool)value;
        }

        private static string Number(IDictionary<string, object> map, string key)
        {
            object value;
            if (!map.TryGetValue(key, out value) || value == null || value is bool)
            {
                return "0";
            }

            long number;
            try
            {
                number = Convert.ToInt64(value, CultureInfo.InvariantCulture);
            }
            catch (Exception)
            {
                return "0";
            }

            return number.ToString(CultureInfo.InvariantCulture);
        }

        private static string Text(IDictionary<string, object> map, string key)
        {
            object value;
            return map != null && map.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
        }
    }

    /// <summary>
    /// The logs being sent, one per player: games.log parts arrive in order (part 1 of n, 2 of n...),
    /// at most 1,900 characters each and 32 KB in all. A new run, or part 1 again, starts over.
    /// Game thread only.
    /// </summary>
    public sealed class RunUploads
    {
        public const int MaxPlayers = 256;
        public const long ForgetMs = 30 * 60 * 1000;

        private sealed class Upload
        {
            public string Run;
            public int Parts;
            public int Received;
            public System.Text.StringBuilder Log = new System.Text.StringBuilder();
            public long TouchedMs;
        }

        private readonly Dictionary<ulong, Upload> _uploads = new Dictionary<ulong, Upload>();

        /// <summary>Null when the part was taken; else why not (a refusal code).</summary>
        public string Accept(ulong sender, string[] args, long nowMs, out int received, out int parts)
        {
            received = 0;
            parts = 0;
            int part;
            if (args == null || args.Length != 4 || !RunWire.ValidRun(args[0])
                || !int.TryParse(args[1], NumberStyles.None, CultureInfo.InvariantCulture, out part)
                || !int.TryParse(args[2], NumberStyles.None, CultureInfo.InvariantCulture, out parts)
                || parts < 1 || parts > RunWire.MaxParts || part < 1 || part > parts
                || args[3] == null || args[3].Length == 0 || args[3].Length > RunWire.ChunkChars)
            {
                return "bad-part";
            }

            Upload upload;
            if (part == 1 || !_uploads.TryGetValue(sender, out upload) || upload.Run != args[0])
            {
                if (part != 1)
                {
                    return "out-of-order";
                }

                if (!_uploads.ContainsKey(sender) && _uploads.Count >= MaxPlayers)
                {
                    Forget(nowMs);
                    if (_uploads.Count >= MaxPlayers)
                    {
                        return "busy";
                    }
                }

                upload = new Upload { Run = args[0], Parts = parts };
                _uploads[sender] = upload;
            }

            if (part != upload.Received + 1 || parts != upload.Parts)
            {
                return "out-of-order";
            }

            if (upload.Log.Length + args[3].Length > RunWire.MaxLogChars)
            {
                _uploads.Remove(sender);
                return "too-long";
            }

            upload.Log.Append(args[3]);
            upload.Received = part;
            upload.TouchedMs = nowMs;
            received = part;
            return null;
        }

        /// <summary>The whole log for that run, when every part arrived (then forgotten); else null.</summary>
        public string Take(ulong sender, string run)
        {
            Upload upload;
            if (!_uploads.TryGetValue(sender, out upload) || upload.Run != run || upload.Received != upload.Parts)
            {
                return null;
            }

            _uploads.Remove(sender);
            return upload.Log.ToString();
        }

        public int Count
        {
            get { return _uploads.Count; }
        }

        private void Forget(long nowMs)
        {
            var old = new List<ulong>();
            foreach (var pair in _uploads)
            {
                if (nowMs - pair.Value.TouchedMs > ForgetMs)
                {
                    old.Add(pair.Key);
                }
            }

            foreach (var key in old)
            {
                _uploads.Remove(key);
            }
        }
    }
}

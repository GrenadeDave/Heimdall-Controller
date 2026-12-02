using System;
using System.Collections.Generic;
using System.Globalization;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5-18 (POST-RELEASE §0b): the rules of the player panel's Welcome page
    /// and first-join tutorial. Engine-free.
    /// </summary>
    public static class WelcomeRules
    {
        public const string Schema = "heimdall.welcome.v1";
        public const string First = "first";
        public const string Every = "every";
        public const string Off = "off";
        public const int MaxMotdChars = 1024;

        /// <summary>The owner's <c>join.welcome</c>; anything else is the default, <c>first</c>.</summary>
        public static string Mode(string raw)
        {
            return raw == Every || raw == Off ? raw : First;
        }

        /// <summary>Open the Welcome page on this join?</summary>
        public static bool ShowWelcome(string mode, bool firstJoin)
        {
            mode = Mode(mode);
            return mode == Every || (mode == First && firstJoin);
        }

        /// <summary>While the panel shows the MOTD, Keen's own stays blank so players don't see it twice.</summary>
        public static bool BlankKeenMotd(string mode)
        {
            return Mode(mode) != Off;
        }

        public static bool ValidTutorial(string state)
        {
            return state == "new" || state == "done" || state == "never";
        }

        public static bool ValidSteamId(string steamId)
        {
            ulong value;
            return steamId != null && steamId.Length > 0 && steamId.Length <= 20 &&
                   ulong.TryParse(steamId, NumberStyles.None, CultureInfo.InvariantCulture, out value) && value != 0;
        }
    }

    /// <summary>One report for the worker to send.</summary>
    public sealed class WelcomeWork
    {
        public string SteamId;
        /// <summary>Set: POST /v1/welcome/join with this joinId.</summary>
        public string JoinId;
        /// <summary>Set: PUT the tutorial flag.</summary>
        public string Tutorial;
    }

    /// <summary>
    /// Each player's welcome state on this node, as the Controller answered it.
    /// Thread-safe: the game thread records joins and reads snapshots (never
    /// blocking), the worker sends the reports and applies the answers.
    /// </summary>
    public sealed class WelcomeBook
    {
        /// <summary>Wait between tries while the Controller is unreachable.</summary>
        public const long RetryMs = 5000;
        /// <summary>Give a join up (state <c>unavailable</c>) after this long without an answer.</summary>
        public const long GiveUpMs = 10 * 60 * 1000;
        public const int MaxPlayers = 1024;

        private sealed class Entry
        {
            public string JoinId;
            public string State = "loading";
            public bool FirstJoin;
            public string Tutorial = "new";
            public long FirstSeenUnixMs;
            public long JoinedAtMs;
            public long NextTryMs;
            public string PendingTutorial;
            public long TutorialNextTryMs;
            public long TouchedMs;

            public Entry Clone()
            {
                return (Entry)MemberwiseClone();
            }
        }

        private readonly object _gate = new object();
        private readonly Dictionary<string, Entry> _players = new Dictionary<string, Entry>(StringComparer.Ordinal);

        public int Count
        {
            get
            {
                lock (_gate)
                {
                    return _players.Count;
                }
            }
        }

        /// <summary>Game thread: a player joined this node. A rejoin starts a new report.</summary>
        public void Joined(string steamId, long nowMs)
        {
            if (!WelcomeRules.ValidSteamId(steamId))
            {
                return;
            }

            lock (_gate)
            {
                Entry previous;
                _players.TryGetValue(steamId, out previous);
                var entry = new Entry
                {
                    JoinId = CommandWorker.NewRequestId(),
                    JoinedAtMs = nowMs,
                    NextTryMs = nowMs,
                    TouchedMs = nowMs
                };
                if (previous != null)
                {
                    // A flag change still on its way survives the rejoin.
                    entry.Tutorial = previous.Tutorial;
                    entry.PendingTutorial = previous.PendingTutorial;
                    entry.TutorialNextTryMs = previous.TutorialNextTryMs;
                }

                _players[steamId] = entry;
                Prune();
            }
        }

        /// <summary>Any thread: set the tutorial flag; false for a bad Steam ID or state.</summary>
        public bool SetTutorial(string steamId, string state, long nowMs)
        {
            if (!WelcomeRules.ValidSteamId(steamId) || !WelcomeRules.ValidTutorial(state))
            {
                return false;
            }

            lock (_gate)
            {
                Entry entry;
                if (!_players.TryGetValue(steamId, out entry))
                {
                    // No join on record here (a reload): the flag still goes to the Controller.
                    entry = new Entry { State = "ready", JoinedAtMs = nowMs, TouchedMs = nowMs };
                    _players[steamId] = entry;
                    Prune();
                }

                if (entry.State == "unavailable")
                {
                    return false; // The Controller never took this join, so it won't take the flag.
                }

                entry.Tutorial = state;
                entry.PendingTutorial = state;
                entry.TutorialNextTryMs = nowMs;
                entry.TouchedMs = nowMs;
                return true;
            }
        }

        /// <summary>
        /// Game thread: the panel's snapshot. <paramref name="mode"/> and
        /// <paramref name="motd"/> are the owner's settings. A player with no join
        /// on record (the plugin reloaded) is reported now and reads <c>loading</c>.
        /// </summary>
        public IDictionary<string, object> Snapshot(string steamId, string mode, string motd, long nowMs)
        {
            if (!WelcomeRules.ValidSteamId(steamId))
            {
                return null;
            }

            Entry entry;
            lock (_gate)
            {
                if (!_players.TryGetValue(steamId, out entry))
                {
                    Joined(steamId, nowMs);
                    entry = _players[steamId];
                }

                entry.TouchedMs = nowMs;
                entry = Copy(entry);
            }

            mode = WelcomeRules.Mode(mode);
            var ready = entry.State == "ready";
            var snapshot = new Dictionary<string, object>(StringComparer.Ordinal);
            snapshot["schema"] = WelcomeRules.Schema;
            snapshot["state"] = entry.State;
            snapshot["mode"] = mode;
            snapshot["firstJoin"] = ready && entry.FirstJoin;
            snapshot["showWelcome"] = ready && WelcomeRules.ShowWelcome(mode, entry.FirstJoin);
            snapshot["offerTutorial"] = ready && entry.FirstJoin && entry.Tutorial == "new";
            snapshot["tutorial"] = entry.Tutorial;
            var text = motd ?? string.Empty;
            snapshot["motd"] = text.Length > WelcomeRules.MaxMotdChars ? text.Substring(0, WelcomeRules.MaxMotdChars) : text;
            snapshot["firstSeenUnixMs"] = entry.FirstSeenUnixMs;
            snapshot["atUnixMs"] = nowMs;
            return snapshot;
        }

        /// <summary>Worker: the reports due now. Joins first, then flags.</summary>
        public List<WelcomeWork> Due(long nowMs)
        {
            var due = new List<WelcomeWork>();
            lock (_gate)
            {
                foreach (var pair in _players)
                {
                    var entry = pair.Value;
                    if (entry.State == "loading" && entry.JoinId != null)
                    {
                        if (nowMs - entry.JoinedAtMs > GiveUpMs)
                        {
                            entry.State = "unavailable";
                            entry.PendingTutorial = null; // never sent without a join (L9-13 #15)
                        }
                        else if (nowMs >= entry.NextTryMs)
                        {
                            due.Add(new WelcomeWork { SteamId = pair.Key, JoinId = entry.JoinId });
                        }
                    }
                }

                foreach (var pair in _players)
                {
                    var entry = pair.Value;
                    // L9-13 #15: the Controller takes a flag only for a player whose
                    // last join it has from this node, so wait for that answer.
                    if (entry.PendingTutorial != null && entry.State == "ready" && nowMs >= entry.TutorialNextTryMs)
                    {
                        due.Add(new WelcomeWork { SteamId = pair.Key, Tutorial = entry.PendingTutorial });
                    }
                }
            }

            return due;
        }

        /// <summary>
        /// Worker: the Controller's answer to a join. <paramref name="answer"/> is
        /// null when there was none (try again later); <paramref name="refused"/>
        /// means it will never be accepted.
        /// </summary>
        public void JoinAnswered(string steamId, string joinId, Dictionary<string, object> answer, bool refused, long nowMs)
        {
            lock (_gate)
            {
                Entry entry;
                if (!_players.TryGetValue(steamId, out entry) || entry.JoinId != joinId)
                {
                    return; // A newer join replaced this one.
                }

                if (refused)
                {
                    entry.State = "unavailable";
                    entry.PendingTutorial = null;
                    return;
                }

                if (answer == null)
                {
                    entry.NextTryMs = nowMs + RetryMs;
                    return;
                }

                object value;
                entry.FirstJoin = answer.TryGetValue("firstJoin", out value) && value is bool && (bool)value;
                if (entry.PendingTutorial == null && answer.TryGetValue("tutorial", out value) && value is string && WelcomeRules.ValidTutorial((string)value))
                {
                    entry.Tutorial = (string)value;
                }

                entry.FirstSeenUnixMs = answer.TryGetValue("firstSeenUnixMs", out value) ? ToLong(value) : 0;
                entry.State = "ready";
            }
        }

        /// <summary>Worker: the answer to a flag change (same arguments as <see cref="JoinAnswered"/>).</summary>
        public void TutorialAnswered(string steamId, string state, bool answered, bool refused, long nowMs)
        {
            lock (_gate)
            {
                Entry entry;
                if (!_players.TryGetValue(steamId, out entry) || entry.PendingTutorial != state)
                {
                    return; // A newer change is on its way.
                }

                if (answered || refused)
                {
                    entry.PendingTutorial = null;
                }
                else
                {
                    entry.TutorialNextTryMs = nowMs + RetryMs;
                }
            }
        }

        private static Entry Copy(Entry entry)
        {
            return entry.Clone();
        }

        private static long ToLong(object value)
        {
            try
            {
                return Convert.ToInt64(value, CultureInfo.InvariantCulture);
            }
            catch (Exception)
            {
                return 0;
            }
        }

        /// <summary>Over the cap: drop the longest-untouched players with nothing left to send.</summary>
        private void Prune()
        {
            while (_players.Count > MaxPlayers)
            {
                string oldest = null;
                long oldestMs = long.MaxValue;
                foreach (var pair in _players)
                {
                    if (pair.Value.PendingTutorial == null && pair.Value.State != "loading" && pair.Value.TouchedMs < oldestMs)
                    {
                        oldest = pair.Key;
                        oldestMs = pair.Value.TouchedMs;
                    }
                }

                if (oldest == null)
                {
                    return;
                }

                _players.Remove(oldest);
            }
        }
    }
}

using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5-19 (COMMANDS.md section 24.3): the game's physical item definitions,
    /// indexed once, for <c>give</c>'s "Search all items" and its check. Engine-free.
    /// </summary>
    public sealed class StaffItems
    {
        public const int MaxResults = 20;

        private readonly Dictionary<string, string> _names = new Dictionary<string, string>(StringComparer.Ordinal);
        private readonly List<KeyValuePair<string, string>> _items = new List<KeyValuePair<string, string>>();

        public bool Loaded { get; private set; }

        public int Count
        {
            get { return _items.Count; }
        }

        /// <summary>Index <c>Type/Subtype</c> ids with their display names. Bad ids are skipped.</summary>
        public void Load(IEnumerable<KeyValuePair<string, string>> items)
        {
            _names.Clear();
            _items.Clear();
            foreach (var item in items)
            {
                if (!StaffForms.ValidItemId(item.Key) || _names.ContainsKey(item.Key))
                {
                    continue;
                }

                var name = string.IsNullOrEmpty(item.Value) || !StaffForms.Clean(item.Value) ? StaffForms.ItemLabel(item.Key) : item.Value.Trim();
                _names[item.Key] = name;
                _items.Add(new KeyValuePair<string, string>(item.Key, name));
            }

            Loaded = true;
        }

        public bool Contains(string id)
        {
            return id != null && _names.ContainsKey(id);
        }

        public string Name(string id)
        {
            string name;
            return id != null && _names.TryGetValue(id, out name) ? name : StaffForms.ItemLabel(id);
        }

        /// <summary>
        /// Up to 20 items whose display name or subtype contains <paramref name="query"/>,
        /// ignoring case, best match first. Empty for a 0 or 1 character query; null for null.
        /// </summary>
        public IList<IDictionary<string, object>> Search(string query)
        {
            if (query == null)
            {
                return null;
            }

            var found = new List<IDictionary<string, object>>();
            query = query.Trim();
            if (query.Length < 2)
            {
                return found;
            }

            var ranked = new List<KeyValuePair<int, KeyValuePair<string, string>>>();
            foreach (var item in _items)
            {
                var subtype = item.Key.Substring(item.Key.IndexOf('/') + 1);
                var rank = Rank(item.Value, subtype, query);
                if (rank >= 0)
                {
                    ranked.Add(new KeyValuePair<int, KeyValuePair<string, string>>(rank, item));
                }
            }

            ranked.Sort(delegate(KeyValuePair<int, KeyValuePair<string, string>> a, KeyValuePair<int, KeyValuePair<string, string>> b)
            {
                var byRank = a.Key.CompareTo(b.Key);
                if (byRank != 0)
                {
                    return byRank;
                }

                var byName = string.Compare(a.Value.Value, b.Value.Value, StringComparison.OrdinalIgnoreCase);
                return byName != 0 ? byName : string.CompareOrdinal(a.Value.Key, b.Value.Key);
            });
            for (var i = 0; i < ranked.Count && i < MaxResults; i++)
            {
                var entry = new Dictionary<string, object>(StringComparer.Ordinal);
                entry["id"] = ranked[i].Value.Key;
                entry["name"] = ranked[i].Value.Value;
                found.Add(entry);
            }

            return found;
        }

        /// <summary>
        /// 0 the exact name, 1 the exact subtype, 2 a name prefix, 3 a subtype prefix,
        /// 4 in the name, 5 in the subtype; -1 none.
        /// </summary>
        private static int Rank(string name, string subtype, string query)
        {
            if (string.Equals(name, query, StringComparison.OrdinalIgnoreCase))
            {
                return 0;
            }

            if (string.Equals(subtype, query, StringComparison.OrdinalIgnoreCase))
            {
                return 1;
            }

            if (name.StartsWith(query, StringComparison.OrdinalIgnoreCase))
            {
                return 2;
            }

            if (subtype.StartsWith(query, StringComparison.OrdinalIgnoreCase))
            {
                return 3;
            }

            if (name.IndexOf(query, StringComparison.OrdinalIgnoreCase) >= 0)
            {
                return 4;
            }

            return subtype.IndexOf(query, StringComparison.OrdinalIgnoreCase) >= 0 ? 5 : -1;
        }
    }

    /// <summary>
    /// L5-19 (COMMANDS.md section 24.2): each actor's capabilities as the
    /// Controller answered them. Thread-safe: the game thread reads (never
    /// blocking), the worker fetches. An entry older than 30 s is fetched again
    /// while the old one is served.
    /// </summary>
    public sealed class StaffBook
    {
        public const long RefreshMs = 30000;
        public const long UnavailableMs = 60000;
        public const long RetryMs = 5000;
        public const int MaxEntries = 256;

        private sealed class Entry
        {
            public Dictionary<string, object> Json;
            public bool Refused;
            public long AnsweredMs;
            public long WaitingSinceMs;
            public bool Wanted;
            public long NextTryMs;
            public long TouchedMs;
        }

        private readonly object _gate = new object();
        private readonly Dictionary<string, Entry> _entries = new Dictionary<string, Entry>(StringComparer.Ordinal);

        /// <summary>
        /// Game thread: the actor's last answer (null while none) and its state:
        /// <c>loading</c>, <c>ready</c> or <c>unavailable</c>. True when a fetch is now wanted.
        /// </summary>
        public bool Read(string steamId, long nowMs, out Dictionary<string, object> json, out string state, out long atMs)
        {
            json = null;
            state = "unavailable";
            atMs = 0;
            if (!CommandParser.IsSteamId(steamId))
            {
                return false;
            }

            lock (_gate)
            {
                Entry entry;
                var wanted = false;
                if (!_entries.TryGetValue(steamId, out entry))
                {
                    entry = new Entry { Wanted = true, WaitingSinceMs = nowMs, NextTryMs = nowMs };
                    _entries[steamId] = entry;
                    wanted = true;
                    Prune();
                }
                else if (!entry.Wanted && nowMs - entry.AnsweredMs > RefreshMs)
                {
                    entry.Wanted = true;
                    entry.WaitingSinceMs = nowMs;
                    entry.NextTryMs = nowMs;
                    wanted = true;
                }

                entry.TouchedMs = nowMs;
                json = entry.Json;
                atMs = entry.AnsweredMs;
                if (entry.Refused)
                {
                    state = "unavailable";
                }
                else if (entry.Json != null)
                {
                    state = "ready";
                }
                else
                {
                    state = nowMs - entry.WaitingSinceMs > UnavailableMs ? "unavailable" : "loading";
                }

                return wanted;
            }
        }

        /// <summary>Worker: the actors to fetch now. Each is not offered again for <see cref="RetryMs"/>.</summary>
        public List<string> Due(long nowMs)
        {
            var due = new List<string>();
            lock (_gate)
            {
                foreach (var pair in _entries)
                {
                    if (pair.Value.Wanted && nowMs >= pair.Value.NextTryMs)
                    {
                        pair.Value.NextTryMs = nowMs + RetryMs;
                        due.Add(pair.Key);
                    }
                }
            }

            return due;
        }

        /// <summary>Worker: the Controller's answer. Null <paramref name="json"/> without <paramref name="refused"/>: no answer, try again.</summary>
        public void Answered(string steamId, Dictionary<string, object> json, bool refused, long nowMs)
        {
            lock (_gate)
            {
                Entry entry;
                if (!_entries.TryGetValue(steamId, out entry))
                {
                    return;
                }

                if (json != null)
                {
                    entry.Json = json;
                    entry.Refused = false;
                }
                else if (refused)
                {
                    entry.Json = null;
                    entry.Refused = true;
                }
                else
                {
                    return;
                }

                entry.AnsweredMs = nowMs;
                entry.Wanted = false;
            }
        }

        /// <summary>After the actor's run: fetch again on the next read (the old answer is served meanwhile).</summary>
        public void Invalidate(string steamId)
        {
            lock (_gate)
            {
                Entry entry;
                if (steamId != null && _entries.TryGetValue(steamId, out entry))
                {
                    entry.AnsweredMs = long.MinValue / 2;
                }
            }
        }

        /// <summary>After a promote or demote: everyone's ranks may have changed.</summary>
        public void InvalidateAll()
        {
            lock (_gate)
            {
                foreach (var entry in _entries.Values)
                {
                    entry.AnsweredMs = long.MinValue / 2;
                }
            }
        }

        public int Count
        {
            get
            {
                lock (_gate)
                {
                    return _entries.Count;
                }
            }
        }

        private void Prune()
        {
            while (_entries.Count > MaxEntries)
            {
                string oldest = null;
                var oldestMs = long.MaxValue;
                foreach (var pair in _entries)
                {
                    if (pair.Value.TouchedMs < oldestMs)
                    {
                        oldest = pair.Key;
                        oldestMs = pair.Value.TouchedMs;
                    }
                }

                _entries.Remove(oldest);
            }
        }
    }

    /// <summary>What Commands knows about one <c>ext.*</c> command for the staff page.</summary>
    public sealed class StaffExtension
    {
        public string Title;
        public string Usage;
        public StaffForm Form;
    }

    /// <summary>L5-19: builds the <c>heimdall.staff.v1.caps</c> snapshot. Engine-free.</summary>
    public static class StaffCaps
    {
        /// <summary>
        /// The panel's snapshot from the Controller's answer (<paramref name="json"/>,
        /// null while none), the extension commands this node knows, and the
        /// owner's <c>give</c> list (already limited to items this world defines).
        /// </summary>
        public static IDictionary<string, object> Compose(Dictionary<string, object> json, string state, long atMs,
            Func<string, StaffExtension> extension, IList<string> giveChoices)
        {
            var snapshot = new Dictionary<string, object>(StringComparer.Ordinal);
            snapshot["schema"] = StaffForms.CapsSchema;
            snapshot["state"] = state;
            snapshot["atUnixMs"] = atMs > 0 ? atMs : 0;
            var commands = new List<IDictionary<string, object>>();
            var ranks = new List<string>();
            var ready = json != null && state == "ready";
            snapshot["rank"] = ready ? Text(json, "rank") : string.Empty;
            snapshot["base"] = ready ? Text(json, "base") : string.Empty;
            snapshot["staff"] = ready && Flag(json, "staff");
            if (ready)
            {
                object value;
                if (json.TryGetValue("ranks", out value) && value is IList)
                {
                    foreach (var rank in (IList)value)
                    {
                        var name = rank as string;
                        if (name != null && StaffForms.ValidRankName(name))
                        {
                            ranks.Add(name);
                        }
                    }
                }

                if (json.TryGetValue("commands", out value) && value is IList)
                {
                    foreach (var item in (IList)value)
                    {
                        var entry = Command(item as IDictionary<string, object>, extension, giveChoices);
                        if (entry != null)
                        {
                            commands.Add(entry);
                        }
                    }
                }
            }

            snapshot["ranks"] = ranks;
            snapshot["commands"] = commands;
            return snapshot;
        }

        private static IDictionary<string, object> Command(IDictionary<string, object> answer, Func<string, StaffExtension> extension, IList<string> giveChoices)
        {
            if (answer == null)
            {
                return null;
            }

            var name = Text(answer, "name");
            var level = Text(answer, "level");
            string title;
            string usage;
            StaffForm form;
            bool targetsPlayer;
            bool runnable;
            if (name.StartsWith("ext.", StringComparison.Ordinal))
            {
                var known = extension != null ? extension(name) : null;
                if (known == null)
                {
                    return null; // Not registered here (any more).
                }

                title = known.Title ?? string.Empty;
                usage = known.Usage ?? string.Empty;
                form = known.Form ?? StaffForms.DefaultExtension(name);
                targetsPlayer = StaffForms.TargetsPlayer(form);
                runnable = true;
            }
            else
            {
                var spec = CommandCatalog.Find(name);
                if (spec == null)
                {
                    return null; // A command this plugin build doesn't have.
                }

                title = spec.Summary;
                usage = spec.Usage;
                form = StaffForms.Builtin(name);
                targetsPlayer = Flag(answer, "targetsPlayer");
                runnable = form != null;
            }

            var entry = new Dictionary<string, object>(StringComparer.Ordinal);
            entry["name"] = name;
            entry["title"] = title;
            entry["usage"] = usage;
            entry["level"] = level;
            entry["staff"] = level == "moderator" || level == "admin" || level == "owner";
            entry["runnable"] = runnable;
            entry["targetsPlayer"] = targetsPlayer;
            entry["confirm"] = form != null && form.Confirm;
            var args = new List<IDictionary<string, object>>();
            if (form != null)
            {
                foreach (var arg in form.Args)
                {
                    var copy = arg;
                    if (arg.Kind == "item")
                    {
                        copy = arg.Copy();
                        copy.Choices = new List<string>(giveChoices ?? new string[0]);
                    }

                    args.Add(copy.ToDictionary());
                }
            }

            entry["args"] = args;
            return entry;
        }

        private static string Text(IDictionary<string, object> json, string key)
        {
            object value;
            return json.TryGetValue(key, out value) && value is string ? (string)value : string.Empty;
        }

        private static bool Flag(IDictionary<string, object> json, string key)
        {
            object value;
            return json.TryGetValue(key, out value) && value is bool && (bool)value;
        }
    }
}

using System;
using System.Collections.Generic;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;

namespace Heimdall.Native.Commands
{
    /// <summary>One write waiting for the Controller: its exact bytes, so a re-send is a replay.</summary>
    public sealed class OutboxEntry
    {
        /// <summary>Unique per write, for example <c>outcome:&lt;requestId&gt;</c>.</summary>
        public string Key;
        public string Path;
        /// <summary>The serialized JSON body, sent exactly as it was the first time.</summary>
        public string Body;
        public long FirstUnixMs;
        public int Attempts;
    }

    /// <summary>
    /// L5-14: writes the node made but could not get the Controller to acknowledge
    /// (three tries ended uncertain), kept in a file next to the bridge credential and
    /// re-sent with the same bytes on later passes and after a restart, until the
    /// Controller accepts or definitively refuses them. Every route it carries replays
    /// a resend (request ID or event key), so an earlier attempt that did land is harmless.
    /// Bounded: at most <see cref="MaxEntries"/>, each kept at most <see cref="MaxAgeMs"/>;
    /// anything dropped is returned to the caller to report. Thread-safe.
    /// </summary>
    public sealed class Outbox
    {
        public const int MaxEntries = 512;
        public const long MaxAgeMs = 7L * 24 * 3600 * 1000;
        public const int MaxBodyChars = 64 * 1024;
        private const int MaxFileChars = 8 * 1024 * 1024;

        private readonly string _path;
        private readonly List<OutboxEntry> _entries = new List<OutboxEntry>();
        private readonly object _gate = new object();

        public Outbox(string path)
        {
            _path = path;
            Load();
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

        /// <summary>
        /// Keep a write. A key already held keeps its first bytes and time. Returns the
        /// entries pushed out to stay within <see cref="MaxEntries"/> (oldest first).
        /// </summary>
        public List<OutboxEntry> Add(string key, string path, string body, long nowUnixMs)
        {
            var dropped = new List<OutboxEntry>();
            if (string.IsNullOrEmpty(key) || string.IsNullOrEmpty(path) || body == null || body.Length > MaxBodyChars)
            {
                return dropped;
            }

            lock (_gate)
            {
                if (_entries.Exists(entry => entry.Key == key))
                {
                    return dropped;
                }

                while (_entries.Count >= MaxEntries)
                {
                    dropped.Add(_entries[0]);
                    _entries.RemoveAt(0);
                }

                _entries.Add(new OutboxEntry { Key = key, Path = path, Body = body, FirstUnixMs = nowUnixMs });
                Save();
            }

            return dropped;
        }

        /// <summary>Replace a key's bytes (the respawn events carried to the next report).</summary>
        public void Put(string key, string path, string body, long nowUnixMs)
        {
            if (string.IsNullOrEmpty(key) || body == null || body.Length > MaxBodyChars)
            {
                return;
            }

            lock (_gate)
            {
                var held = _entries.Find(entry => entry.Key == key);
                if (held != null)
                {
                    held.Body = body;
                    held.Path = path;
                }
                else
                {
                    if (_entries.Count >= MaxEntries)
                    {
                        return;
                    }

                    _entries.Add(new OutboxEntry { Key = key, Path = path, Body = body, FirstUnixMs = nowUnixMs });
                }

                Save();
            }
        }

        public OutboxEntry Find(string key)
        {
            lock (_gate)
            {
                return _entries.Find(entry => entry.Key == key);
            }
        }

        /// <summary>Entries to send, oldest first, leaving out keys that start with <paramref name="skipPrefix"/>.</summary>
        public List<OutboxEntry> Pending(string skipPrefix)
        {
            lock (_gate)
            {
                return _entries.FindAll(entry => skipPrefix == null || !entry.Key.StartsWith(skipPrefix, StringComparison.Ordinal));
            }
        }

        public void Attempted(OutboxEntry entry)
        {
            lock (_gate)
            {
                entry.Attempts++;
                Save();
            }
        }

        public bool Remove(string key)
        {
            lock (_gate)
            {
                if (_entries.RemoveAll(entry => entry.Key == key) == 0)
                {
                    return false;
                }

                Save();
                return true;
            }
        }

        /// <summary>Drop entries older than <see cref="MaxAgeMs"/>; returns them to report.</summary>
        public List<OutboxEntry> Expire(long nowUnixMs)
        {
            lock (_gate)
            {
                var old = _entries.FindAll(entry => nowUnixMs - entry.FirstUnixMs > MaxAgeMs);
                if (old.Count > 0)
                {
                    _entries.RemoveAll(entry => nowUnixMs - entry.FirstUnixMs > MaxAgeMs);
                    Save();
                }

                return old;
            }
        }

        private void Save()
        {
            if (_path == null)
            {
                return;
            }

            try
            {
                var list = new List<Dictionary<string, object>>();
                foreach (var entry in _entries)
                {
                    var data = new Dictionary<string, object>();
                    data["key"] = entry.Key;
                    data["path"] = entry.Path;
                    data["body"] = entry.Body;
                    data["firstUnixMs"] = entry.FirstUnixMs;
                    data["attempts"] = entry.Attempts;
                    list.Add(data);
                }

                var serializer = new JavaScriptSerializer { MaxJsonLength = MaxFileChars };
                var temp = _path + ".tmp";
                File.WriteAllText(temp, serializer.Serialize(list), new UTF8Encoding(false));
                if (File.Exists(_path))
                {
                    File.Replace(temp, _path, null);
                }
                else
                {
                    File.Move(temp, _path);
                }
            }
            catch (Exception)
            {
                // The in-memory list still sends; only a restart before then loses it.
            }
        }

        private void Load()
        {
            if (_path == null || !File.Exists(_path))
            {
                return;
            }

            try
            {
                var text = File.ReadAllText(_path);
                if (text.Length > MaxFileChars)
                {
                    return;
                }

                var serializer = new JavaScriptSerializer { MaxJsonLength = MaxFileChars };
                var list = serializer.Deserialize<List<Dictionary<string, object>>>(text);
                foreach (var data in list ?? new List<Dictionary<string, object>>())
                {
                    var key = KitJson.Text(data, "key");
                    var path = KitJson.Text(data, "path");
                    var body = KitJson.Text(data, "body");
                    object first, attempts;
                    data.TryGetValue("firstUnixMs", out first);
                    data.TryGetValue("attempts", out attempts);
                    if (!string.IsNullOrEmpty(key) && path != null && path.StartsWith("/v1/", StringComparison.Ordinal) &&
                        body != null && body.Length <= MaxBodyChars && _entries.Count < MaxEntries &&
                        !_entries.Exists(entry => entry.Key == key))
                    {
                        _entries.Add(new OutboxEntry
                        {
                            Key = key,
                            Path = path,
                            Body = body,
                            FirstUnixMs = KitJson.Long(first, 0),
                            Attempts = (int)Math.Min(int.MaxValue, Math.Max(0, KitJson.Long(attempts, 0))),
                        });
                    }
                }
            }
            catch (Exception)
            {
                // A torn or foreign file holds nothing usable; the stale-reserve reconcile
                // still settles kit claims, and outcomes are audit only.
            }
        }
    }
}

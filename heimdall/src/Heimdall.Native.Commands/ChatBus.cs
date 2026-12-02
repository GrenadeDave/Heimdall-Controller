using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Threading;
using Heimdall.Native.Destination;

namespace Heimdall.Native.Commands
{
    /// <summary>One chat line from another node, for the tick to rebroadcast.</summary>
    public sealed class BusMessage
    {
        public long Seq;
        public string OriginNode;
        public string Author;
        public string AuthorName;
        public string Text;
    }

    /// <summary>A post the Controller refused for good (muted, banned, invalid).</summary>
    public sealed class BusRefusal
    {
        public ulong Author;
        public string Error;
    }

    /// <summary>
    /// L5 slice D: the Commands half of L1's cross-server chat bus
    /// (<c>heimdall/COMMANDS.md</c> section 12). Engine-free and off the game
    /// thread: the tick only enqueues posts and takes messages.
    ///
    /// <list type="bullet">
    /// <item>The poster thread sends <c>POST /v1/chat</c>. Each post keeps its
    /// <c>requestId</c> and bytes across retries, so a lost reply replays rather
    /// than duplicates.</item>
    /// <item>The reader thread long-polls <c>GET /v1/chat?after=&amp;wait=25</c>,
    /// skips this node's own messages and saves the cursor after each batch, so
    /// a restarted node resumes after the last batch it took: nothing is shown
    /// twice. A first start (no cursor) or a 410 resumes at the latest message.</item>
    /// </list>
    /// </summary>
    public sealed class ChatBus : IDisposable
    {
        public const string Schema = "heimdall.chat.v1";
        public const int MaxPending = 64;
        public const int MaxInbound = 256;
        public const int MaxPostAttempts = 5;
        /// <summary>Long-poll wait. Slice E: 10 s (was 25), so the mute refresh after each poll lands within ~10 s.</summary>
        public const int WaitSeconds = 10;
        /// <summary>Slice E: the mute snapshot is refreshed after a poll at most this often.</summary>
        public const int MuteRefreshMilliseconds = 5000;
        public const int MaxTextChars = 512;

        private readonly BridgeClient _poster;
        private readonly BridgeClient _reader;
        private readonly string _node;
        private readonly string _cursorPath;
        private readonly Action<string, string[]> _report;
        private readonly ManualResetEvent _stop = new ManualResetEvent(false);
        private readonly AutoResetEvent _posted = new AutoResetEvent(false);
        private readonly object _gate = new object();
        private readonly Queue<Pending> _pending = new Queue<Pending>();
        private readonly Queue<BusMessage> _inbound = new Queue<BusMessage>();
        private readonly Queue<BusRefusal> _refusals = new Queue<BusRefusal>();
        private Thread _posterThread;
        private Thread _readerThread;
        private long _cursor = -1;
        private int _dropped;
        private volatile bool _enabled;
        private long _lastMuteRefresh = long.MinValue;

        /// <summary>Slice E: the fresh mute snapshot (reader thread), for the worker's local check.</summary>
        public Action<HashSet<string>> MutesRefreshed;

        /// <summary>Slice E: the Controller refused a post as muted; mark the author at once.</summary>
        public Action<string> AuthorMuted;

        private sealed class Pending
        {
            public ulong Author;
            public Dictionary<string, object> Body;
            public int Attempts;
        }

        public ChatBus(BridgeCredential credential, IBridgeTransport transport, string cursorPath, Action<string, string[]> report)
        {
            if (credential == null)
            {
                throw new ArgumentNullException("credential");
            }

            _node = credential.Node;
            _cursorPath = cursorPath;
            _report = report ?? delegate { };
            _poster = new BridgeClient(credential, transport, _stop, 3, 200, 5000);
            // One attempt per long poll; the loop itself is the retry.
            _reader = new BridgeClient(credential, transport, _stop, 1, 0, (WaitSeconds + 10) * 1000);
            _cursor = LoadCursor(cursorPath);
        }

        /// <summary>Set by the tick from the operator's <c>chat.bus</c> setting.</summary>
        public bool Enabled
        {
            get { return _enabled; }
            set { _enabled = value; }
        }

        public string Node
        {
            get { return _node; }
        }

        /// <summary>The last seq taken (-1 = none yet).</summary>
        public long Cursor
        {
            get { return Interlocked.Read(ref _cursor); }
        }

        public void Start()
        {
            _posterThread = new Thread(PostLoop) { IsBackground = true, Name = "heimdall-chat-post" };
            _readerThread = new Thread(ReadLoop) { IsBackground = true, Name = "heimdall-chat-read" };
            _posterThread.Start();
            _readerThread.Start();
        }

        /// <summary>
        /// Stop both threads. Never holds up a server shutdown for a long poll:
        /// the reader may be inside a 25 s GET, so it gets a short join and is
        /// left to end on its own (a background thread that only touches this
        /// object's queues and its cursor file).
        /// </summary>
        public void Dispose()
        {
            _stop.Set();
            _posted.Set();
            if (_posterThread != null && !_posterThread.Join(6000))
            {
                _report("chat-bus-stop-timeout", new[] { "thread", _posterThread.Name });
            }

            if (_readerThread != null)
            {
                _readerThread.Join(1000);
            }
        }

        // ---- tick side (never blocks) ------------------------------------

        /// <summary>Queue a local player's global chat line. False when disabled, invalid or full.</summary>
        public bool TryPost(ulong author, string authorName, string text, long nowUnixMs)
        {
            if (!_enabled || author == 0 || string.IsNullOrEmpty(text) || text.Length > MaxTextChars)
            {
                return false;
            }

            var body = new Dictionary<string, object>();
            body["requestId"] = CommandWorker.NewRequestId();
            body["author"] = author.ToString(CultureInfo.InvariantCulture);
            body["authorName"] = authorName ?? string.Empty;
            body["channel"] = "global";
            body["text"] = text;
            body["sentUnixMs"] = nowUnixMs;
            lock (_gate)
            {
                if (_pending.Count >= MaxPending)
                {
                    _dropped++;
                    return false;
                }

                _pending.Enqueue(new Pending { Author = author, Body = body });
            }

            _posted.Set();
            return true;
        }

        public bool TryTake(out BusMessage message)
        {
            lock (_gate)
            {
                message = _inbound.Count > 0 ? _inbound.Dequeue() : null;
                return message != null;
            }
        }

        public bool TryTakeRefusal(out BusRefusal refusal)
        {
            lock (_gate)
            {
                refusal = _refusals.Count > 0 ? _refusals.Dequeue() : null;
                return refusal != null;
            }
        }

        // ---- poster ------------------------------------------------------

        private void PostLoop()
        {
            while (!_stop.WaitOne(0))
            {
                try
                {
                    while (PostOne())
                    {
                    }
                }
                catch (Exception error)
                {
                    _report("chat-bus-error", new[] { "side", "post", "type", error.GetType().Name });
                }

                _posted.WaitOne(1000);
            }
        }

        /// <summary>Send the oldest pending post. Public for the offline suite. False when nothing was sent.</summary>
        public bool PostOne()
        {
            Pending next;
            int dropped;
            lock (_gate)
            {
                dropped = _dropped;
                _dropped = 0;
                next = _pending.Count > 0 ? _pending.Peek() : null;
            }

            if (dropped > 0)
            {
                _report("chat-bus-full", new[] { "dropped", dropped.ToString(CultureInfo.InvariantCulture) });
            }

            if (next == null)
            {
                return false;
            }

            next.Attempts++;
            var result = _poster.Post("/v1/chat", next.Body);
            var requestId = (string)next.Body["requestId"];
            if (result.Outcome == BridgeOutcome.Uncertain && next.Attempts < MaxPostAttempts && !_stop.WaitOne(0))
            {
                // Same requestId and bytes next time: a post that did land replays.
                _report("chat-post-retry", new[] { "requestId", requestId, "status", result.Status.ToString(CultureInfo.InvariantCulture) });
                _stop.WaitOne(1000);
                return true;
            }

            lock (_gate)
            {
                _pending.Dequeue();
                if (result.Outcome == BridgeOutcome.Refused && _refusals.Count < MaxPending)
                {
                    _refusals.Enqueue(new BusRefusal { Author = next.Author, Error = result.Field("error") });
                }
            }

            var muted = AuthorMuted;
            if (result.Outcome == BridgeOutcome.Refused && result.Field("error") == "muted" && muted != null)
            {
                muted((string)next.Body["author"]);
            }

            _report("chat-posted", new[]
            {
                "requestId", requestId, "author", (string)next.Body["author"], "status", result.Status.ToString(CultureInfo.InvariantCulture),
                "seq", result.Field("seq"), "replay", result.Field("replay"), "error", result.Field("error"),
                "attempts", next.Attempts.ToString(CultureInfo.InvariantCulture)
            });
            return true;
        }

        // ---- reader ------------------------------------------------------

        private void ReadLoop()
        {
            while (!_stop.WaitOne(0))
            {
                var pause = 0;
                try
                {
                    pause = _enabled ? ReadOnce(WaitSeconds) : 1000;
                    if (_enabled)
                    {
                        RefreshMutes(Environment.TickCount, false);
                    }
                }
                catch (Exception error)
                {
                    _report("chat-bus-error", new[] { "side", "read", "type", error.GetType().Name });
                    pause = 2000;
                }

                if (pause > 0)
                {
                    _stop.WaitOne(pause);
                }
            }
        }

        /// <summary>
        /// Slice E: read <c>GET /v1/commands/mutes</c> on the reader thread (at most
        /// every <see cref="MuteRefreshMilliseconds"/> unless forced) and hand the set
        /// to <see cref="MutesRefreshed"/>. Public for the offline suite.
        /// </summary>
        public bool RefreshMutes(long nowTicks, bool force)
        {
            var callback = MutesRefreshed;
            if (callback == null || (!force && _lastMuteRefresh != long.MinValue && unchecked(nowTicks - _lastMuteRefresh) < MuteRefreshMilliseconds))
            {
                return false;
            }

            _lastMuteRefresh = nowTicks;
            var result = _reader.Get("/v1/commands/mutes");
            if (result.Outcome != BridgeOutcome.Accepted || result.Json == null)
            {
                return false;
            }

            callback(CommandWorker.Subjects(result.Json, "mutes"));
            return true;
        }

        /// <summary>One read. Public for the offline suite. Returns how long to pause before the next.</summary>
        public int ReadOnce(int waitSeconds)
        {
            var cursor = Cursor;
            var path = cursor < 0
                ? "/v1/chat?after=latest"
                : "/v1/chat?after=" + cursor.ToString(CultureInfo.InvariantCulture) + "&wait=" + waitSeconds.ToString(CultureInfo.InvariantCulture);
            var result = _reader.Get(path);
            if (_stop.WaitOne(0))
            {
                // Shutting down: nothing will show this batch, so do not move
                // the cursor past it. The next start reads it again.
                return 0;
            }

            if (result.Status == 410)
            {
                var resume = Number(result.Json, "next", -1);
                _report("chat-cursor-expired", new[] { "cursor", cursor.ToString(CultureInfo.InvariantCulture), "next", resume.ToString(CultureInfo.InvariantCulture) });
                SetCursor(resume);
                return 0;
            }

            if (result.Outcome != BridgeOutcome.Accepted || result.Json == null)
            {
                _report("chat-read-failed", new[] { "status", result.Status.ToString(CultureInfo.InvariantCulture), "error", result.Field("error") });
                return 2000;
            }

            var next = Number(result.Json, "next", cursor);
            var taken = new List<BusMessage>();
            object list;
            if (cursor >= 0 && result.Json.TryGetValue("messages", out list) && list is ArrayList)
            {
                foreach (var item in (ArrayList)list)
                {
                    var entry = item as Dictionary<string, object>;
                    if (entry == null)
                    {
                        continue;
                    }

                    var message = new BusMessage
                    {
                        Seq = Number(entry, "seq", 0),
                        OriginNode = Clean(Text(entry, "originNode")),
                        Author = Clean(Text(entry, "author")),
                        AuthorName = Clean(Text(entry, "authorName")),
                        Text = Clean(Text(entry, "text")).Trim()
                    };
                    if (message.Seq <= cursor || message.OriginNode == _node || message.Text.Length == 0)
                    {
                        continue;
                    }

                    taken.Add(message);
                }
            }

            lock (_gate)
            {
                foreach (var message in taken)
                {
                    if (_inbound.Count >= MaxInbound)
                    {
                        _inbound.Dequeue();
                        _dropped++;
                    }

                    _inbound.Enqueue(message);
                }
            }

            if (taken.Count > 0 || cursor < 0)
            {
                _report("chat-read", new[]
                {
                    "after", cursor.ToString(CultureInfo.InvariantCulture), "next", next.ToString(CultureInfo.InvariantCulture),
                    "taken", taken.Count.ToString(CultureInfo.InvariantCulture)
                });
            }

            if (next != cursor)
            {
                SetCursor(next);
            }

            return 0;
        }

        private void SetCursor(long value)
        {
            Interlocked.Exchange(ref _cursor, value);
            if (string.IsNullOrEmpty(_cursorPath) || value < 0)
            {
                return;
            }

            try
            {
                var temp = _cursorPath + ".tmp";
                File.WriteAllText(temp, value.ToString(CultureInfo.InvariantCulture), new UTF8Encoding(false));
                if (File.Exists(_cursorPath))
                {
                    File.Replace(temp, _cursorPath, null);
                }
                else
                {
                    File.Move(temp, _cursorPath);
                }
            }
            catch (Exception error)
            {
                _report("chat-cursor-unsaved", new[] { "type", error.GetType().Name });
            }
        }

        /// <summary>The saved cursor, or -1 (start at the latest message).</summary>
        public static long LoadCursor(string path)
        {
            try
            {
                long value;
                if (!string.IsNullOrEmpty(path) && File.Exists(path) &&
                    long.TryParse(File.ReadAllText(path).Trim(), NumberStyles.None, CultureInfo.InvariantCulture, out value))
                {
                    return value;
                }
            }
            catch (Exception)
            {
            }

            return -1;
        }

        /// <summary>
        /// Slice G (security review): text from another server is shown here as
        /// one plain line. Control characters (newlines included) become spaces,
        /// and the invisible direction and zero-width characters that can make a
        /// line look like something else are removed, so a player can't fake a
        /// "[Server]" line on other servers.
        /// </summary>
        public static string Clean(string value)
        {
            if (string.IsNullOrEmpty(value))
            {
                return string.Empty;
            }

            var text = new StringBuilder(value.Length);
            foreach (var character in value)
            {
                if ((character >= '‪' && character <= '‮') || (character >= '⁦' && character <= '⁩') ||
                    (character >= '​' && character <= '‏') || character == '﻿' || character == '؜')
                {
                    continue;
                }

                text.Append(char.IsControl(character) ? ' ' : character);
            }

            return text.ToString();
        }

        /// <summary>The rebroadcast author: the operator prefix ({node} filled in) and the name.</summary>
        public static string DisplayAuthor(string prefix, BusMessage message)
        {
            var name = message.AuthorName.Length > 0 ? message.AuthorName : message.Author;
            var head = (prefix ?? string.Empty).Replace("{node}", message.OriginNode).Trim();
            var text = head.Length > 0 ? head + " " + name : name;
            return text.Length > 96 ? text.Substring(0, 96) : text;
        }

        private static long Number(Dictionary<string, object> json, string key, long fallback)
        {
            object value;
            if (json == null || !json.TryGetValue(key, out value) || value == null)
            {
                return fallback;
            }

            try
            {
                return Convert.ToInt64(value, CultureInfo.InvariantCulture);
            }
            catch (Exception)
            {
                return fallback;
            }
        }

        private static string Text(Dictionary<string, object> json, string key)
        {
            object value;
            return json.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
        }
    }
}

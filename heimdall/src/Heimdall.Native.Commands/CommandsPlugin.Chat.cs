using System;
using System.Globalization;
using System.IO;
using Heimdall.Native.Destination;
using Sandbox.Game.Multiplayer;
using Sandbox.Game.World;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5 slice D on the game thread: chat mutes and the chat bus. Only memory
    /// work happens here; <see cref="ChatBus"/> does the HTTP on its own threads.
    /// </summary>
    public sealed partial class CommandsPlugin
    {
        private const int BusMessagesPerFrame = 16;
        private const byte GlobalChannel = 0;
        private readonly System.Collections.Generic.Queue<ulong> _mutedNotices = new System.Collections.Generic.Queue<ulong>();
        private ChatBus _bus;
        private bool _busStateReported;
        private bool _labMode;

        private void InitChat(BridgeCredential credential, string bridgePath)
        {
            if (credential == null)
            {
                return;
            }

            // Beside the bridge file (the instance's heimdall folder), so a restart resumes.
            var cursor = Path.Combine(Path.GetDirectoryName(Path.GetFullPath(bridgePath)) ?? ".", "chat-cursor.txt");
            _bus = new ChatBus(credential, null, cursor, delegate(string name, string[] fields) { _worker.Report(name, fields); });
            // Slice E: a mute issued on any node applies here within one poll.
            _bus.MutesRefreshed = _worker.ApplyMutes;
            _bus.AuthorMuted = _worker.MarkMuted;
            _worker.Report("chat-bus-init", "cursor", _bus.Cursor.ToString(CultureInfo.InvariantCulture), "cursorFile", cursor);
            _bus.Start();
        }

        private void DisposeChat()
        {
            if (_bus != null)
            {
                _bus.Dispose();
                _bus = null;
            }
        }

        /// <summary>
        /// Plain (non-command) chat from the player-chat prefix. False hides it.
        /// A muted player's global chat is refused here, before Keen broadcasts it.
        /// </summary>
        private bool OnPlayerText(ulong author, string text, byte channel)
        {
            // The server's own messages (!say, auto-say, bus rebroadcasts, the
            // Remote API echo) are never muted and never posted: no loops.
            if (author == 0 || author == Sync.MyId)
            {
                return true;
            }

            if (_worker.IsMuted(author))
            {
                _worker.Report("chat-muted", "author", author.ToString(CultureInfo.InvariantCulture), "channel", channel.ToString(CultureInfo.InvariantCulture));
                lock (_inboxGate)
                {
                    if (_mutedNotices.Count < MaxInbox)
                    {
                        _mutedNotices.Enqueue(author);
                    }
                }

                return false;
            }

            if (channel == GlobalChannel && _bus != null && _bus.Enabled)
            {
                MyPlayer player;
                var name = MySession.Static != null && MySession.Static.Players.TryGetPlayerBySteamId(author, out player) && player != null
                    ? player.DisplayName ?? string.Empty
                    : string.Empty;
                if (!_bus.TryPost(author, name, text, NowMs()))
                {
                    _worker.Report("chat-not-posted", "author", author.ToString(CultureInfo.InvariantCulture));
                }
            }

            return true;
        }

        private void ChatTick()
        {
            while (true)
            {
                ulong muted;
                lock (_inboxGate)
                {
                    if (_mutedNotices.Count == 0)
                    {
                        break;
                    }

                    muted = _mutedNotices.Dequeue();
                }

                Send(muted, string.Empty, "You are muted; your message was not sent.");
            }

            if (_bus == null)
            {
                return;
            }

            var enabled = _worker.Settings.ChatBus;
            if (!_busStateReported || enabled != _bus.Enabled)
            {
                _busStateReported = true;
                _bus.Enabled = enabled;
                _worker.Report("chat-bus", "enabled", enabled ? "true" : "false", "node", _bus.Node);
            }

            var prefix = _worker.Settings.ChatPrefix;
            for (var i = 0; i < BusMessagesPerFrame; i++)
            {
                BusMessage message;
                if (!_bus.TryTake(out message))
                {
                    break;
                }

                var author = ChatBus.DisplayAuthor(prefix, message);
                Broadcast(message.Text, author);
                // Slice G: players' chat text is not written to the server's report
                // file in production; only its length. The lab (inject on) keeps
                // the text, which the live proofs match on.
                _worker.Report("chat-rebroadcast", "seq", message.Seq.ToString(CultureInfo.InvariantCulture), "origin", message.OriginNode,
                    "author", message.Author, "shownAs", author, "chars", message.Text.Length.ToString(CultureInfo.InvariantCulture),
                    "text", _labMode ? CommandWorker.Truncate(message.Text, 120) : string.Empty);
            }

            BusRefusal refusal;
            while (_bus.TryTakeRefusal(out refusal))
            {
                if (refusal.Error == "muted" || refusal.Error == "banned")
                {
                    Send(refusal.Author, string.Empty, "The other servers did not take your message (" + refusal.Error + ").");
                }
            }
        }

        private void MuteOrUnmute(CommandVerdict verdict, out string text)
        {
            var job = verdict.Job;
            if (!verdict.Committed)
            {
                text = "The Controller did not confirm the " + job.Command.Name + "; nothing changed.";
                return;
            }

            text = job.Command.Name == "mute" ? "Muted " + job.Target + " on every server." : "Unmuted " + job.Target + ".";
            _worker.Report("mute-applied", "requestId", job.RequestId, "command", job.Command.Name, "subject", job.TargetSubject);
        }
    }
}

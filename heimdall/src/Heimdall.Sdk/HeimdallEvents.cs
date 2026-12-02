using System;
using System.Collections.Generic;
using System.Collections.ObjectModel;
using System.Threading;
using Heimdall.Sdk.Wire;

namespace Heimdall.Sdk
{
    /// <summary>
    /// Event kinds Heimdall publishes (PLUGIN-ECOSYSTEM.md section 4.3). Each
    /// event's <see cref="HeimdallEvent.Fields"/> are listed there; new kinds
    /// and fields may be added, so ignore what you do not know.
    /// </summary>
    public static class HeimdallEventKinds
    {
        /// <summary>A command finished: <c>requestId, command, actor, outcome (succeeded|failed), detail</c>.</summary>
        public const string CommandCompleted = "command.completed";

        /// <summary>A player connected: <c>steamId, name</c>.</summary>
        public const string PlayerJoined = "player.joined";

        /// <summary>Slice E: a player left this server (`steamId`).</summary>
        public const string PlayerLeft = "player.left";

        /// <summary><c>!grids delete</c> removed an archived group: <c>requestId, archiveId, entityIds, durable</c>.</summary>
        public const string CleanupGridsDeleted = "cleanup.grids-deleted";

        /// <summary>A backup command finished: <c>requestId, command, actor, ok, detail</c>.</summary>
        public const string BackupCommandCompleted = "backup.command-completed";

        /// <summary>Planned, published by the Backup plugin (L2): <c>archiveId, reason, entityIds</c>.</summary>
        public const string BackupArchived = "backup.archived";

        /// <summary>Planned, published by the Backup plugin (L2): <c>jobId, removed, archived</c>.</summary>
        public const string CleanupRun = "cleanup.run";

        /// <summary>Planned, published by the Destination plugin (L1): <c>transferId, entityId, direction (in|out), peerNode, outcome</c>.</summary>
        public const string Transfer = "transfer";
    }

    /// <summary>One event. Immutable.</summary>
    public sealed class HeimdallEvent
    {
        internal HeimdallEvent(IDictionary<string, object> data)
        {
            Kind = SdkWire.Text(data, "kind");
            Source = SdkWire.Text(data, "source");
            AtUnixMs = SdkWire.Number(data, "atUnixMs");
            Fields = new ReadOnlyDictionary<string, object>(new Dictionary<string, object>(data));
        }

        public string Kind { get; private set; }

        /// <summary>The publishing plugin, for example <c>heimdall.native.commands</c>.</summary>
        public string Source { get; private set; }

        public long AtUnixMs { get; private set; }

        /// <summary>Every field, including <c>kind</c>, <c>source</c> and <c>atUnixMs</c>.</summary>
        public IDictionary<string, object> Fields { get; private set; }

        public string Text(string key)
        {
            return SdkWire.Text(Fields, key);
        }
    }

    /// <summary>
    /// Subscribe to, and publish, Heimdall events. Delivery is by the host on
    /// the game thread, a bounded batch per frame, each subscriber inside its
    /// own guard: do not block in a subscriber. Delivery is at most once and
    /// in publish order; when the host's queue (256) is full the oldest event
    /// is dropped. Without a host, nothing is delivered.
    /// </summary>
    public static class HeimdallEvents
    {
        /// <summary>Returns a handle; dispose it to unsubscribe.</summary>
        public static IDisposable Subscribe(Action<HeimdallEvent> handler)
        {
            if (handler == null)
            {
                throw new ArgumentNullException("handler");
            }

            Action<IDictionary<string, object>> slot = delegate(IDictionary<string, object> data)
            {
                handler(new HeimdallEvent(data));
            };
            var list = SdkWire.SharedList<Action<IDictionary<string, object>>>(SdkWire.SubscribersSlot);
            lock (list)
            {
                list.Add(slot);
            }

            return new Subscription(slot);
        }

        /// <summary>
        /// Publish an event of your own (kind <c>&lt;plugin&gt;.&lt;event&gt;</c>, field
        /// values of BCL types). Never blocks and never does I/O; false when no
        /// host is loaded.
        /// </summary>
        public static bool Publish(string source, string kind, IDictionary<string, object> fields)
        {
            var publish = AppDomain.CurrentDomain.GetData(SdkWire.PublishSlot) as Action<IDictionary<string, object>>;
            if (publish == null || string.IsNullOrEmpty(kind))
            {
                return false;
            }

            var data = fields != null ? new Dictionary<string, object>(fields) : new Dictionary<string, object>();
            data["schema"] = SdkWire.EventSchema;
            data["kind"] = kind;
            data["source"] = source ?? string.Empty;
            data["atUnixMs"] = SdkWire.NowUnixMs();
            publish(data);
            return true;
        }

        private sealed class Subscription : IDisposable
        {
            private readonly Action<IDictionary<string, object>> _slot;
            private int _disposed;

            public Subscription(Action<IDictionary<string, object>> slot)
            {
                _slot = slot;
            }

            public void Dispose()
            {
                if (Interlocked.Exchange(ref _disposed, 1) != 0)
                {
                    return;
                }

                var list = SdkWire.SharedList<Action<IDictionary<string, object>>>(SdkWire.SubscribersSlot);
                lock (list)
                {
                    list.Remove(_slot);
                }
            }
        }
    }
}

using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;
using Heimdall.Sdk.Wire;

namespace Heimdall.Native.Commands
{
    /// <summary>An SDK extension command as the host knows it.</summary>
    public sealed class ExtensionCommand
    {
        public CommandSpec Spec;
        public string Plugin;
        public string Name;
        public string Level;
        public string Owner;

        /// <summary>
        /// L5-19: the staff form fields the plugin declared, as plain values (its
        /// definition's <c>args</c>); null when none. Checked by <c>StaffForms.ExtensionForm</c>.
        /// </summary>
        public object DeclaredArgs;

        /// <summary>L5-19: the panel must confirm before a staff run.</summary>
        public bool Confirm;
    }

    /// <summary>
    /// The host half of the Heimdall SDK (PLUGIN-ECOSYSTEM.md section 4). It
    /// owns the publish slot and the event queue, reads the command
    /// definitions SDK plugins put in the shared slot, and builds what the
    /// worker posts to the Controller. Pure memory: no I/O on any thread, so
    /// the offline suite drives it directly.
    /// </summary>
    public sealed class SdkHost
    {
        public const int MaxEvents = 256;
        public const int ExtensionMaxArgs = 16;
        public const string RegistrationSchema = "heimdall.command-extensions.v1";
        public const string Source = "heimdall.native.commands";

        private readonly object _eventGate = new object();
        private readonly Queue<IDictionary<string, object>> _events = new Queue<IDictionary<string, object>>();
        private Dictionary<string, ExtensionCommand> _commands = new Dictionary<string, ExtensionCommand>();
        private Action<IDictionary<string, object>> _publish;
        private string _version;
        private string _signature = string.Empty;
        private int _droppedEvents;
        private int _subscriberErrors;

        public int DroppedEvents
        {
            get { lock (_eventGate) { return _droppedEvents; } }
        }

        public int SubscriberErrors
        {
            get { return _subscriberErrors; }
        }

        public void Install(string version)
        {
            _version = version;
            _publish = Enqueue;
            var domain = AppDomain.CurrentDomain;
            domain.SetData(SdkWire.PublishSlot, _publish);
            domain.SetData(SdkWire.HostSlot, version);
        }

        public void Uninstall()
        {
            var domain = AppDomain.CurrentDomain;
            if (ReferenceEquals(domain.GetData(SdkWire.PublishSlot), _publish))
            {
                domain.SetData(SdkWire.PublishSlot, null);
                domain.SetData(SdkWire.HostSlot, null);
                domain.SetData(SdkWire.ClusterSlot, null);
            }
        }

        // ---- commands ---------------------------------------------------------

        public ExtensionCommand Find(string wireName)
        {
            ExtensionCommand command;
            return wireName != null && _commands.TryGetValue(wireName, out command) ? command : null;
        }

        public IEnumerable<ExtensionCommand> Commands
        {
            get { return _commands.Values; }
        }

        /// <summary>
        /// Re-read the shared definitions. True when the set changed; then
        /// <paramref name="body"/> is the Controller registration to post.
        /// Invalid definitions are skipped and named in <paramref name="skipped"/>.
        /// </summary>
        public bool Refresh(out Dictionary<string, object> body, out List<string> skipped)
        {
            body = null;
            skipped = new List<string>();
            var list = SdkWire.SharedList<IDictionary<string, object>>(SdkWire.CommandsSlot);
            IDictionary<string, object>[] definitions;
            lock (list)
            {
                definitions = list.ToArray();
            }

            var next = new Dictionary<string, ExtensionCommand>();
            var signature = new StringBuilder();
            foreach (var definition in definitions)
            {
                var command = Parse(definition);
                if (command == null || next.ContainsKey(command.Spec.Name) || next.Count >= SdkWire.MaxCommandsPerHost)
                {
                    skipped.Add(SdkWire.Text(definition, "wireName"));
                    continue;
                }

                next[command.Spec.Name] = command;
            }

            var names = new List<string>(next.Keys);
            names.Sort(StringComparer.Ordinal);
            var entries = new List<object>();
            foreach (var name in names)
            {
                var command = next[name];
                signature.Append(name).Append('|').Append(command.Level).Append('|').Append(command.Spec.Usage).Append('|')
                    .Append(command.Spec.Summary).Append('|').Append(command.Spec.CooldownSeconds).Append('\n');
                var entry = new Dictionary<string, object>();
                entry["name"] = name;
                entry["level"] = command.Level;
                entry["usage"] = command.Spec.Usage;
                entry["summary"] = command.Spec.Summary;
                entries.Add(entry);
            }

            _commands = next;
            var text = signature.ToString();
            if (text == _signature)
            {
                return false;
            }

            _signature = text;
            body = RegistrationBody(entries);
            return true;
        }

        public static Dictionary<string, object> RegistrationBody(List<object> entries)
        {
            var body = new Dictionary<string, object>();
            body["schema"] = RegistrationSchema;
            body["commands"] = entries;
            return body;
        }

        /// <summary>The same rules as HeimdallCommands.Validate and the Controller; null when invalid.</summary>
        public static ExtensionCommand Parse(IDictionary<string, object> definition)
        {
            if (SdkWire.Text(definition, "schema") != SdkWire.CommandSchema)
            {
                return null;
            }

            var plugin = SdkWire.Text(definition, "plugin");
            var name = SdkWire.Text(definition, "name");
            var level = SdkWire.Text(definition, "level");
            var usage = SdkWire.Text(definition, "usage");
            var summary = SdkWire.Text(definition, "summary");
            var cooldown = SdkWire.Number(definition, "cooldownSeconds");
            if (!SdkWire.ValidWord(plugin) || SdkWire.ReservedPlugin(plugin) || !SdkWire.ValidWord(name) ||
                SdkWire.Text(definition, "wireName") != SdkWire.WireName(plugin, name) ||
                (level != "player" && level != "moderator" && level != "admin") ||
                usage.Length > SdkWire.MaxUsageChars || summary.Length > SdkWire.MaxSummaryChars ||
                HasControl(usage) || HasControl(summary) || cooldown < 0 || cooldown > SdkWire.MaxCooldownSeconds)
            {
                return null;
            }

            return new ExtensionCommand
            {
                Spec = new CommandSpec(SdkWire.WireName(plugin, name), usage.Length > 0 ? usage : "!" + plugin + " " + name, summary,
                    0, ExtensionMaxArgs, (int)cooldown),
                Plugin = plugin,
                Name = name,
                Level = level,
                Owner = SdkWire.Text(definition, "owner"),
                DeclaredArgs = definition.ContainsKey("args") ? definition["args"] : null,
                Confirm = definition.ContainsKey("confirm") && definition["confirm"] is bool && (bool)definition["confirm"]
            };
        }

        private static bool HasControl(string text)
        {
            foreach (var c in text)
            {
                if (char.IsControl(c))
                {
                    return true;
                }
            }

            return false;
        }

        // ---- events -----------------------------------------------------------

        /// <summary>The publish slot: any thread, never blocks. The oldest event goes when full.</summary>
        public void Enqueue(IDictionary<string, object> data)
        {
            if (data == null)
            {
                return;
            }

            var copy = new Dictionary<string, object>(data);
            lock (_eventGate)
            {
                if (_events.Count >= MaxEvents)
                {
                    _events.Dequeue();
                    _droppedEvents++;
                }

                _events.Enqueue(copy);
            }
        }

        /// <summary>The host's own events, through the same queue.</summary>
        public void Publish(string kind, params object[] pairs)
        {
            var data = new Dictionary<string, object>();
            data["schema"] = SdkWire.EventSchema;
            data["kind"] = kind;
            data["source"] = Source;
            data["atUnixMs"] = SdkWire.NowUnixMs();
            for (var i = 0; i + 1 < pairs.Length; i += 2)
            {
                data[Convert.ToString(pairs[i], CultureInfo.InvariantCulture)] = pairs[i + 1];
            }

            Enqueue(data);
        }

        /// <summary>Game thread: deliver up to <paramref name="max"/> events, each subscriber guarded. Returns how many.</summary>
        public int Deliver(int max)
        {
            var batch = new List<IDictionary<string, object>>();
            lock (_eventGate)
            {
                while (batch.Count < max && _events.Count > 0)
                {
                    batch.Add(_events.Dequeue());
                }
            }

            if (batch.Count == 0)
            {
                return 0;
            }

            var list = SdkWire.SharedList<Action<IDictionary<string, object>>>(SdkWire.SubscribersSlot);
            Action<IDictionary<string, object>>[] subscribers;
            lock (list)
            {
                subscribers = list.ToArray();
            }

            foreach (var data in batch)
            {
                foreach (var subscriber in subscribers)
                {
                    try
                    {
                        // Each subscriber gets its own copy: none can change what the next one sees.
                        subscriber(new Dictionary<string, object>(data));
                    }
                    catch (Exception)
                    {
                        _subscriberErrors++;
                    }
                }
            }

            return batch.Count;
        }

        // ---- cluster ----------------------------------------------------------

        /// <summary>Swap in a new cluster snapshot (readers never see a half-built one).</summary>
        public static void PublishCluster(string node, string controller, long sectorsAt, object[] sectors, object[] localPlayers)
        {
            PublishCluster(node, controller, sectorsAt, sectors, localPlayers, null, 0);
        }

        /// <summary>
        /// Slice E: with the Controller's cluster-wide list (<c>GET /v1/presence</c>
        /// players). Null means it is not available: presence is <c>local-only</c>.
        /// </summary>
        public static void PublishCluster(string node, string controller, long sectorsAt, object[] sectors, object[] localPlayers,
            object[] clusterPlayers, long presenceAt)
        {
            var data = new Dictionary<string, object>();
            data["schema"] = SdkWire.ClusterSchema;
            data["node"] = node ?? string.Empty;
            data["atUnixMs"] = SdkWire.NowUnixMs();
            data["controller"] = controller;
            data["sectorsAtUnixMs"] = sectorsAt;
            data["sectors"] = sectors ?? new object[0];
            data["localPlayers"] = localPlayers ?? new object[0];
            data["clusterPlayers"] = clusterPlayers ?? new object[0];
            data["presenceAtUnixMs"] = presenceAt;
            data["presence"] = clusterPlayers != null ? "cluster" : "local-only";
            AppDomain.CurrentDomain.SetData(SdkWire.ClusterSlot, data);
        }

        /// <summary>Slice E: <c>GET /v1/presence</c> players as SDK player entries (null when unavailable).</summary>
        public static object[] PlayersFromPresence(Dictionary<string, object> presence)
        {
            object players;
            if (presence == null || SdkWire.Text(presence, "state") != "available" ||
                !presence.TryGetValue("players", out players) || !(players is System.Collections.IEnumerable))
            {
                return null;
            }

            var result = new List<object>();
            foreach (var item in (System.Collections.IEnumerable)players)
            {
                var player = item as Dictionary<string, object>;
                if (player == null || result.Count >= 4096)
                {
                    continue;
                }

                var entry = new Dictionary<string, object>();
                entry["steamId"] = SdkWire.Text(player, "steamId");
                entry["name"] = SdkWire.Text(player, "name");
                entry["node"] = SdkWire.Text(player, "node");
                entry["factionTag"] = SdkWire.Text(player, "factionTag");
                entry["joinedUnixMs"] = SdkWire.Number(player, "joinedUnixMs");
                result.Add(entry);
            }

            return result.ToArray();
        }

        /// <summary>The atlas topology's sectors as SDK sector entries.</summary>
        public static object[] SectorsFromAtlas(Dictionary<string, object> atlas)
        {
            var result = new List<object>();
            object topology;
            if (atlas == null || !atlas.TryGetValue("topology", out topology) || !(topology is Dictionary<string, object>))
            {
                return result.ToArray();
            }

            object sectors;
            if (!((Dictionary<string, object>)topology).TryGetValue("sectors", out sectors) || !(sectors is System.Collections.IEnumerable))
            {
                return result.ToArray();
            }

            foreach (var item in (System.Collections.IEnumerable)sectors)
            {
                var sector = item as Dictionary<string, object>;
                if (sector == null || result.Count >= 1024)
                {
                    continue;
                }

                var entry = new Dictionary<string, object>();
                entry["id"] = SdkWire.Text(sector, "id");
                entry["name"] = SdkWire.Text(sector, "name");
                entry["role"] = SdkWire.Text(sector, "role");
                entry["node"] = SdkWire.Text(sector, "owner");
                result.Add(entry);
            }

            return result.ToArray();
        }
    }
}

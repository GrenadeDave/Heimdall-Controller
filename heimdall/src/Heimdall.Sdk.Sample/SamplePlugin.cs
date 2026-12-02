using System;
using System.Collections.Generic;
using System.Text;
using System.Threading;
using Heimdall.Sdk;
using VRage.Plugins;

namespace Heimdall.Sdk.Sample
{
    /// <summary>
    /// The Heimdall SDK sample: four chat commands and an event subscription,
    /// in the way a third-party plugin author would write them.
    ///
    /// <list type="bullet">
    /// <item><c>!sample hello [name]</c> (player): replies at once with the actor's rank and node.</item>
    /// <item><c>!sample cluster</c> (player): the cluster snapshot (sectors, local players).</item>
    /// <item><c>!sample events</c> (moderator): the last events this plugin saw.</item>
    /// <item><c>!sample slow</c> (player): finishes from a worker thread two seconds later,
    /// to show that slow work never runs on the game thread.</item>
    /// </list>
    ///
    /// The plugin never checks ranks or writes audit rows itself: Heimdall does
    /// both before the handler runs, and records the reply as the outcome.
    /// </summary>
    public sealed class SamplePlugin : IPlugin
    {
        public const string PluginWord = "sample";
        private const int Remembered = 16;

        private readonly List<IDisposable> _registrations = new List<IDisposable>();
        private readonly Queue<string> _recent = new Queue<string>();
        private readonly object _gate = new object();

        public void Init(object gameInstance)
        {
            // In memory only: no I/O, valid in either load order with Commands.
            _registrations.Add(HeimdallCommands.Register(
                new CommandInfo(PluginWord, "hello")
                {
                    Usage = "!sample hello [name]",
                    Summary = "Say hello (SDK sample).",
                    CooldownSeconds = 2
                },
                Hello));
            _registrations.Add(HeimdallCommands.Register(
                new CommandInfo(PluginWord, "cluster") { Usage = "!sample cluster", Summary = "Show what this server knows about the cluster." },
                Cluster));
            _registrations.Add(HeimdallCommands.Register(
                new CommandInfo(PluginWord, "events")
                {
                    MinimumRank = HeimdallRank.Moderator,
                    Usage = "!sample events",
                    Summary = "Show the last Heimdall events this plugin saw."
                },
                Events));
            _registrations.Add(HeimdallCommands.Register(
                new CommandInfo(PluginWord, "slow") { Usage = "!sample slow", Summary = "Finish from a worker thread." },
                Slow));
            _registrations.Add(HeimdallEvents.Subscribe(Remember));
        }

        public void Update()
        {
        }

        public void Dispose()
        {
            foreach (var registration in _registrations)
            {
                registration.Dispose();
            }

            _registrations.Clear();
        }

        private static void Hello(CommandContext context)
        {
            var name = context.Arguments.Count > 0 ? string.Join(" ", context.Arguments) : (context.IsConsole ? "console" : context.Actor);
            var cluster = HeimdallCluster.Current;
            context.Reply("Hello " + name + "! You are " + context.Rank + " on node " +
                          (cluster.Node.Length > 0 ? cluster.Node : "?") + " (" + cluster.Sectors.Count + " sector(s) known).",
                "hello;args=" + context.Arguments.Count);
        }

        private static void Cluster(CommandContext context)
        {
            var cluster = HeimdallCluster.Current;
            var text = new StringBuilder("Node " + cluster.Node + ", Controller " + cluster.Controller + ", presence " + cluster.Presence + ".");
            text.Append("\nSectors: ").Append(cluster.Sectors.Count).Append(" (here: ").Append(cluster.LocalSectors.Count).Append(')');
            foreach (var sector in cluster.LocalSectors)
            {
                text.Append("\n  ").Append(sector.Name).Append(" [").Append(sector.Role).Append(']');
            }

            text.Append("\nPlayers here: ").Append(cluster.LocalPlayers.Count);
            context.Reply(text.ToString(), "sectors=" + cluster.Sectors.Count + ";players=" + cluster.LocalPlayers.Count);
        }

        private void Events(CommandContext context)
        {
            string[] recent;
            lock (_gate)
            {
                recent = _recent.ToArray();
            }

            context.Reply(recent.Length == 0 ? "No events yet." : "Last events:\n" + string.Join("\n", recent), "events=" + recent.Length);
        }

        private static void Slow(CommandContext context)
        {
            // Long work belongs on your own thread; the context may be finished
            // from any thread within 300 s.
            ThreadPool.QueueUserWorkItem(delegate
            {
                Thread.Sleep(2000);
                context.Reply("Finished on a worker thread.", "slow;thread=" + Thread.CurrentThread.ManagedThreadId);
            });
        }

        private void Remember(HeimdallEvent heimdallEvent)
        {
            var line = heimdallEvent.Kind + " " + heimdallEvent.Text("command") + " " + heimdallEvent.Text("outcome") + heimdallEvent.Text("steamId");
            lock (_gate)
            {
                _recent.Enqueue(line.Trim());
                while (_recent.Count > Remembered)
                {
                    _recent.Dequeue();
                }
            }
        }
    }
}

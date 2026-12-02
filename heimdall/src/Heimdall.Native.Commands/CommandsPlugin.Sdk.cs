using System;
using System.Collections.Generic;
using System.Globalization;
using Sandbox.Game.World;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5 slice C: the host side of the Heimdall SDK on the game thread.
    /// Everything here is memory work; the Controller registration and the
    /// atlas read run on the worker.
    /// </summary>
    public sealed partial class CommandsPlugin
    {
        private const int SdkRefreshMilliseconds = 1000;
        private const int ClusterMilliseconds = 5000;
        private const int EventsPerFrame = 32;
        private const int MaxClusterPlayers = 256;

        private void SdkTick()
        {
            var now = NowMs();
            if (_lastSdkRefreshMs == long.MinValue || now - _lastSdkRefreshMs >= SdkRefreshMilliseconds)
            {
                _lastSdkRefreshMs = now;
                Dictionary<string, object> body;
                List<string> skipped;
                if (_sdk.Refresh(out body, out skipped))
                {
                    var names = new List<string>();
                    foreach (var command in _sdk.Commands)
                    {
                        names.Add(command.Spec.Name + "=" + command.Level + "@" + command.Owner);
                    }

                    names.Sort(StringComparer.Ordinal);
                    _worker.Report("sdk-commands", "count", names.Count.ToString(CultureInfo.InvariantCulture),
                        "commands", string.Join(",", names.ToArray()), "skipped", string.Join(",", skipped.ToArray()));
                    _worker.SetRegistration(body);
                }
            }

            if (_lastClusterMs == long.MinValue || now - _lastClusterMs >= ClusterMilliseconds)
            {
                _lastClusterMs = now;
                var players = new List<object>();
                foreach (var player in MySession.Static.Players.GetOnlinePlayers())
                {
                    if (players.Count >= MaxClusterPlayers)
                    {
                        break;
                    }

                    var entry = new Dictionary<string, object>();
                    entry["steamId"] = player.Id.SteamId.ToString(CultureInfo.InvariantCulture);
                    entry["identityId"] = player.Identity != null ? player.Identity.IdentityId : 0L;
                    entry["name"] = player.DisplayName ?? string.Empty;
                    players.Add(entry);
                }

                SdkHost.PublishCluster(_node, _worker.ControllerState, _worker.SectorsAtUnixMs, _worker.Sectors, players.ToArray(),
                    _worker.ClusterPlayers, _worker.ClusterPlayersAtUnixMs);
            }

            _sdk.Deliver(EventsPerFrame);
        }

        /// <summary>A built-in or SDK command spec by wire name.</summary>
        private CommandSpec SpecFor(string wireName)
        {
            return CommandCatalog.Find(wireName) ?? ExtensionSpec(wireName);
        }

        private CommandSpec ExtensionSpec(string wireName)
        {
            var extension = _sdk.Find(wireName);
            return extension != null ? extension.Spec : null;
        }
    }
}

using System;
using System.Collections.Generic;
using System.Globalization;
using Heimdall.Sdk;
using HeimdallClient;
using Sandbox.ModAPI;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// L7-06: the Games page. <c>games.show</c> is an SDK command (ranks,
    /// cooldown, audit) that reads L8's arcade wallet snapshot
    /// (<c>heimdall.arcade.v1.wallet</c>). It is read-only: the page shows the
    /// chip balance, recent history and the games list, and wires no buy, sell,
    /// gift, claim or bet action. Off unless the owner sets HEIMDALL_PANEL_GAMES=1.
    /// </summary>
    public sealed partial class PanelPlugin
    {
        private bool _gamesOn;
        private PanelSwitches _switches = new PanelSwitches();

        /// <summary>The slot is read again on a request at most this often (Commands may fetch its settings after start).</summary>
        private const int SwitchRefreshMs = 30000;
        private int _switchesReadAt;

        /// <summary>
        /// L7-07a: the owner's switches from Commands' slot heimdall.commands.v1.panel (the
        /// operator's PUT /v1/panel/settings; the supervisor passes no HEIMDALL_* variables),
        /// with HEIMDALL_PANEL_FIX / HEIMDALL_PANEL_GAMES as the lab's override when set.
        /// Read at start, at session-ready, and on a request at most every 30 s; a change is reported.
        /// </summary>
        private void LoadSwitches()
        {
            RefreshSwitches(true);
        }

        private void RefreshSwitches(bool force)
        {
            var now = Environment.TickCount;
            if (!force && unchecked(now - _switchesReadAt) < SwitchRefreshMs)
            {
                return;
            }

            _switchesReadAt = now;
            var slot = AppDomain.CurrentDomain.GetData(PanelSettings.Slot) as Func<IDictionary<string, object>>;
            var next = PanelSettings.Load(slot, Environment.GetEnvironmentVariable(FixRules.SwitchVariable), Environment.GetEnvironmentVariable(GamesView.SwitchVariable),
                Environment.GetEnvironmentVariable(SpawnVariable), Environment.GetEnvironmentVariable(KeepHoursVariable));
            var changed = !next.SameAs(_switches) || force;
            _switches = next;
            _fixOn = next.FixEnabled;
            _gamesOn = next.GamesEnabled;
            _spawnSet = next.SpawnSet;
            _spawn = new VRageMath.Vector3D(next.SpawnX, next.SpawnY, next.SpawnZ);
            _keepHours = next.KeepLimitHours;
            if (changed)
            {
                _report.Write(next.Warning.Length > 0 ? "panel-settings-warning" : "panel-settings", "slot", slot != null ? "present" : "absent", "source", next.Source,
                    "warning", next.Warning, "fixEnabled", next.FixEnabled, "gamesEnabled", next.GamesEnabled,
                    "fixFromEnvironment", next.FixFromEnvironment, "gamesFromEnvironment", next.GamesFromEnvironment,
                    "spawnSet", next.SpawnSet, "spawnFromEnvironment", next.SpawnFromEnvironment, "keepLimitHours", next.KeepLimitHours, "keepFromEnvironment", next.KeepFromEnvironment);
            }
        }

        /// <summary>L7-07b: off, cluster, node or zone:id for the player's character now; null with no body or no slot.</summary>
        private string PveHere(ulong steamId)
        {
            var slot = AppDomain.CurrentDomain.GetData(PveBadge.Slot) as Func<double, double, double, string>;
            if (slot == null)
            {
                return null;
            }

            // Where the player is (what they control, else their character); else the identity's own
            // character, which is also how the lab's bodies, with no client behind them, are found.
            var at = PanelGrids.PlayerPosition(steamId);
            if (!at.HasValue)
            {
                var character = CharacterOf(MyAPIGateway.Players.TryGetIdentityId(steamId));
                if (character == null)
                {
                    return null;
                }

                at = character.PositionComp.GetPosition();
            }

            try
            {
                return PveBadge.Normalize(slot(at.Value.X, at.Value.Y, at.Value.Z));
            }
            catch (Exception error)
            {
                _report.Write("step-error", "step", "pve-status", "error", error.GetType().Name, "message", error.Message);
                return null;
            }
        }

        private void RegisterGamesCommands()
        {
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "games")
            {
                Usage = "!panel games",
                Summary = "Your arcade chips (play money) and the games on this server.",
                CooldownSeconds = GamesView.CooldownSeconds
            }, Games));
            _report.Write("games-commands", "gamesEnabled", _gamesOn, "walletSlot", AppDomain.CurrentDomain.GetData(GamesView.WalletSlot) != null ? "present" : "absent");
        }

        private Func<string, IDictionary<string, object>> _labWalletSlot;
        private IDictionary<string, object> _labWallet;
        private bool _labWalletThrows;

        /// <summary>
        /// Lab only (the inject runs only in a lab build with the inject folder set):
        /// kind "wallet" installs a stand-in for L8's heimdall.arcade.v1.wallet slot
        /// that answers the entry's "wallet" object (L8-A1's snapshot shape), or
        /// throws when "throw" is true; "remove": true takes it away. A slot the
        /// lab did not install (L8's own) is never replaced.
        /// </summary>
        private bool LabGamesEntry(string kind, string file, Dictionary<string, object> entry)
        {
            if (kind != "wallet")
            {
                return false;
            }

            var current = AppDomain.CurrentDomain.GetData(GamesView.WalletSlot);
            if (current != null && !ReferenceEquals(current, _labWalletSlot))
            {
                _report.Write("lab-wallet", "file", file, "ok", false, "reason", "slot-taken");
                return true;
            }

            object remove;
            if (entry.TryGetValue("remove", out remove) && remove is bool && (bool)remove)
            {
                AppDomain.CurrentDomain.SetData(GamesView.WalletSlot, null);
                _labWalletSlot = null;
                _report.Write("lab-wallet", "file", file, "ok", true, "slot", "removed");
                return true;
            }

            object wallet;
            object throws;
            _labWallet = entry.TryGetValue("wallet", out wallet) ? wallet as IDictionary<string, object> : null;
            _labWalletThrows = entry.TryGetValue("throw", out throws) && throws is bool && (bool)throws;
            if (_labWalletSlot == null)
            {
                _labWalletSlot = LabWallet;
            }

            AppDomain.CurrentDomain.SetData(GamesView.WalletSlot, _labWalletSlot);
            _report.Write("lab-wallet", "file", file, "ok", true, "slot", "installed", "throws", _labWalletThrows);
            return true;
        }

        private IDictionary<string, object> LabWallet(string steam)
        {
            if (_labWalletThrows)
            {
                throw new InvalidOperationException("lab wallet failure");
            }

            var copy = _labWallet == null ? new Dictionary<string, object>() : new Dictionary<string, object>(_labWallet);
            copy["steamId"] = steam;
            return copy;
        }

        private void Games(CommandContext context)
        {
            RefreshSwitches(false);
            if (!_gamesOn)
            {
                context.Fail(GamesView.OffText, "games-off");
                return;
            }

            var slot = AppDomain.CurrentDomain.GetData(GamesView.WalletSlot) as Func<string, IDictionary<string, object>>;
            if (slot == null)
            {
                context.Fail("The arcade is not running on this server.", "no-arcade");
                return;
            }

            IDictionary<string, object> data;
            try
            {
                data = slot(context.ActorSteamId.ToString(CultureInfo.InvariantCulture));
            }
            catch (Exception error)
            {
                _report.Write("step-error", "step", "games-wallet", "error", error.GetType().Name, "message", error.Message);
                context.Fail("Your arcade wallet is unavailable right now.", "arcade-error");
                return;
            }

            var snapshot = GamesView.Read(data);
            Keep(context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpGames,
                Status = HeimdallPanelMessage.StatusOk,
                Text = snapshot.State == "loading" ? "Loading your arcade wallet..." : snapshot.State == "unavailable" ? "Your arcade wallet is unavailable right now." : string.Empty,
                Meta = GamesView.Meta(snapshot),
                Columns = GamesView.Columns,
                Cells = GamesView.Cells(snapshot)
            });
            context.Reply(GamesView.ChatText(snapshot), "games;state=" + snapshot.State + ";balance=" + snapshot.Balance.ToString(CultureInfo.InvariantCulture)
                + ";games=" + snapshot.Games.Count.ToString(CultureInfo.InvariantCulture));
        }
    }
}

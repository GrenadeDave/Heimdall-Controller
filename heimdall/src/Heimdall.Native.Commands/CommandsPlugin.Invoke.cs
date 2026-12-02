using System;
using System.Collections.Generic;
using System.Globalization;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// SDK invoke (L7, for the in-game player panel; COMMANDS.md section 16):
    /// run a registered SDK command (<c>ext.*</c>) as a player without a chat
    /// reply. The run is exactly a chat command's run: parse, cooldown,
    /// resolve, Controller authorize (audit row, origin recorded), handler,
    /// outcome. Only the private reply goes to the caller's callback instead
    /// of chat, exactly once. Bookkeeping and limits: <see cref="InvokeBroker"/>.
    ///
    /// Slot <c>heimdall.sdk.v1.invoke</c> = <c>Func&lt;IDictionary&lt;string, object&gt;, bool&gt;</c>,
    /// called on the game thread. Request: <c>actorSteamId</c> (decimal string,
    /// from the network sender, never a payload), <c>command</c>,
    /// <c>arguments</c> (string[]), <c>origin</c>, <c>callback</c>. False only
    /// when full or unloading. Callback (game thread): <c>requestId</c>,
    /// <c>status</c> (ok, failed, denied, unavailable, cooldown, busy, refused),
    /// <c>text</c>, <c>reason</c>, <c>rank</c>, <c>cooldownSeconds</c>.
    /// </summary>
    public sealed partial class CommandsPlugin
    {
        public const string InvokeSlot = "heimdall.sdk.v1.invoke";

        /// <summary>
        /// <c>Func&lt;string, bool&gt;</c>: would invoke take this name (allowed and known)? Read-only;
        /// runs nothing. The panel asks it for <c>backup.restore</c> to show "restores open soon".
        /// </summary>
        public const string InvokableSlot = "heimdall.sdk.v1.invokable";
        private const int InvokesPerFrame = 8;

        private readonly InvokeBroker _invokes = new InvokeBroker();
        private Func<IDictionary<string, object>, bool> _invoke;
        private Func<string, bool> _invokable;

        private void InstallInvoke()
        {
            _invokes.KnownCommand = name => name.StartsWith("ext.", StringComparison.Ordinal) ? ExtensionSpec(name) != null : CommandCatalog.Find(name) != null;
            _invokes.OnError = delegate(string command, string error)
            {
                if (_worker != null)
                {
                    _worker.Report("step-error", "step", "invoke-callback", "command", command, "type", error);
                }
            };
            _cooldowns.Override = name => _worker != null ? _worker.Settings.ExtensionCooldown(name) : -1;
            _invoke = Invoke;
            AppDomain.CurrentDomain.SetData(InvokeSlot, _invoke);
            _invokable = _invokes.Accepts;
            AppDomain.CurrentDomain.SetData(InvokableSlot, _invokable);
        }

        private void UninstallInvoke()
        {
            var domain = AppDomain.CurrentDomain;
            if (_invoke != null && ReferenceEquals(domain.GetData(InvokeSlot), _invoke))
            {
                domain.SetData(InvokeSlot, null);
            }

            if (_invokable != null && ReferenceEquals(domain.GetData(InvokableSlot), _invokable))
            {
                domain.SetData(InvokableSlot, null);
            }

            _invoke = null;
            _invokable = null;
            _invokes.Clear();
        }

        private bool Invoke(IDictionary<string, object> request)
        {
            if (request == null || _worker == null || _hookedSession == null)
            {
                return false;
            }

            return _invokes.Offer(request, NowMs());
        }

        /// <summary>On the tick: start queued runs, a few per frame, after chat's inbox.</summary>
        private void InvokeTick()
        {
            _invokes.Sweep(NowMs());
            for (var i = 0; i < InvokesPerFrame; i++)
            {
                InvokeRequest request;
                if (!_invokes.TryTake(out request))
                {
                    return;
                }

                var taken = request;
                _worker.Report("command-invoked", "actor", taken.SteamId.ToString(CultureInfo.InvariantCulture), "command", taken.Command, "origin", taken.Origin);
                Guard("invoke", delegate { Accept(taken.SteamId, InvokeBroker.ChatText(taken.Command, taken.Arguments), taken); });
                if (!taken.Completed && !taken.Held)
                {
                    // Accept threw before the run had a request ID.
                    _invokes.Refuse(taken, "failed", "The command failed.", "step-error", 0);
                }
            }
        }

        /// <summary>A refusal before the Controller was asked: to the invoker, or as chat.</summary>
        private void Refuse(ulong steamId, InvokeRequest sink, string status, string text, int cooldownSeconds)
        {
            if (sink == null)
            {
                Send(steamId, string.Empty, text);
                return;
            }

            _worker.Report("command-reply", "requestId", string.Empty, "to", "invoke:" + steamId.ToString(CultureInfo.InvariantCulture), "text", text);
            _invokes.Refuse(sink, status, text, status, cooldownSeconds);
        }
    }
}

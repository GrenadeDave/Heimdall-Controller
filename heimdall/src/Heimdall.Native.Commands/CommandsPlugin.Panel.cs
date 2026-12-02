using System;
using System.Collections.Generic;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5-11: the panel's Fix and Games switches come from the Controller's settings
    /// (<c>panel</c> key, set by <c>PUT /v1/panel/settings</c>), not from HEIMDALL_* environment
    /// variables, which the supervisor strips on real installs.
    /// Slot <see cref="PanelSlot"/> (<c>Func&lt;IDictionary&lt;string, object&gt;&gt;</c>) answers
    /// <c>{fixEnabled, gamesEnabled}</c>: a fresh dictionary each call, read-only, never throws.
    /// Before the first settings answer it gives the defaults (Fix on, Games off).
    /// </summary>
    public sealed partial class CommandsPlugin
    {
        public const string PanelSlot = "heimdall.commands.v1.panel";

        private Func<IDictionary<string, object>> _panel;

        private void InstallPanel()
        {
            _panel = PanelSwitches;
            AppDomain.CurrentDomain.SetData(PanelSlot, _panel);
        }

        private void UninstallPanel()
        {
            var domain = AppDomain.CurrentDomain;
            if (_panel != null && ReferenceEquals(domain.GetData(PanelSlot), _panel))
            {
                domain.SetData(PanelSlot, null);
            }

            _panel = null;
        }

        private IDictionary<string, object> PanelSwitches()
        {
            try
            {
                var worker = _worker;
                var settings = worker != null ? worker.Settings : null;
                return (settings != null && settings.Panel != null ? settings.Panel : PanelSettings.Default).ToDictionary();
            }
            catch (Exception)
            {
                return PanelSettings.Default.ToDictionary();
            }
        }
    }
}

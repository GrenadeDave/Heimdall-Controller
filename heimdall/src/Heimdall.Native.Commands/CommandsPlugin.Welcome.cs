using System;
using System.Collections.Generic;
using Sandbox.ModAPI;
using VRage.Game.ModAPI;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5-18 (POST-RELEASE §0b): the server side of the player panel's Welcome
    /// page and first-join tutorial.
    ///
    /// Slots for the player panel (Heimdall.Native.Panel, L7):
    /// <c>heimdall.welcome.v1.state</c> = <c>Func&lt;string, IDictionary&lt;string, object&gt;&gt;</c>
    /// (Steam ID to snapshot: schema, state, mode, showWelcome, firstJoin,
    /// offerTutorial, tutorial, motd, firstSeenUnixMs, atUnixMs) and
    /// <c>heimdall.welcome.v1.tutorial</c> = <c>Func&lt;string, string, bool&gt;</c>
    /// (Steam ID and new, done or never; true when queued). Both are safe on
    /// the game thread and never block.
    ///
    /// While the owner's switch (<c>join.welcome</c>) is not <c>off</c>, Keen's
    /// own message of the day is blanked in memory so players don't see the
    /// text twice; <c>off</c> puts it back. L5-18b (L9-13 #17): the original
    /// is kept in a sidecar first, a cfg saved blank is repaired, and a crash
    /// is undone on the next start (<see cref="KeenMotdGuard"/>).
    /// </summary>
    public sealed partial class CommandsPlugin
    {
        public const string WelcomeStateSlot = "heimdall.welcome.v1.state";
        public const string WelcomeTutorialSlot = "heimdall.welcome.v1.tutorial";

        private Func<string, IDictionary<string, object>> _welcomeState;
        private Func<string, string, bool> _welcomeTutorial;
        private string _keenMotd;
        private string _keenMotdUrl;
        private bool _keenMotdBlanked;
        private KeenMotdGuard _keenGuard;
        private bool _keenRecovered;
        private bool _keenHoldFailedReported;
        private DateTime _keenNextCheck = DateTime.MinValue;

        private void InstallWelcome(string bridgePath)
        {
            var directory = System.IO.Path.GetDirectoryName(System.IO.Path.GetFullPath(bridgePath ?? ".")) ?? ".";
            _keenGuard = new KeenMotdGuard(System.IO.Path.Combine(directory, KeenMotdGuard.FileName));
            _welcomeState = WelcomeSnapshot;
            _welcomeTutorial = (steamId, state) => _worker != null && _worker.WelcomeTutorial(steamId, state);
            AppDomain.CurrentDomain.SetData(WelcomeStateSlot, _welcomeState);
            AppDomain.CurrentDomain.SetData(WelcomeTutorialSlot, _welcomeTutorial);
        }

        private void UninstallWelcome()
        {
            var domain = AppDomain.CurrentDomain;
            if (_welcomeState != null && ReferenceEquals(domain.GetData(WelcomeStateSlot), _welcomeState))
            {
                domain.SetData(WelcomeStateSlot, null);
            }

            if (_welcomeTutorial != null && ReferenceEquals(domain.GetData(WelcomeTutorialSlot), _welcomeTutorial))
            {
                domain.SetData(WelcomeTutorialSlot, null);
            }

            _welcomeState = null;
            _welcomeTutorial = null;
            RestoreKeenMotd();
        }

        private IDictionary<string, object> WelcomeSnapshot(string steamId)
        {
            if (_worker == null)
            {
                return null;
            }

            var settings = _worker.Settings;
            return _worker.Welcome.Snapshot(steamId, settings.JoinWelcome, settings.Motd, UnixNowMs());
        }

        /// <summary>On the tick: keep Keen's MOTD blank while the Welcome page shows Heimdall's.</summary>
        private void WelcomeTick()
        {
            var settings = _worker.Settings;
            if (!settings.Loaded)
            {
                return;
            }

            if (!_keenRecovered)
            {
                _keenRecovered = true;
                RecoverKeenMotd();
            }

            if (WelcomeRules.BlankKeenMotd(settings.JoinWelcome))
            {
                BlankKeenMotd();
                GuardKeenCfg(false);
            }
            else
            {
                RestoreKeenMotd();
            }
        }

        private static IMyConfigDedicated KeenConfig()
        {
            return MyAPIGateway.Utilities != null ? MyAPIGateway.Utilities.ConfigDedicated : null;
        }

        /// <summary>
        /// L9-13 #17: at load, put back an original that a crash left in the
        /// sidecar, in memory and (if it was saved blank) in the cfg file. A
        /// blank cfg written after the plugin's last heartbeat is the owner's
        /// edit, and it stays blank.
        /// </summary>
        private void RecoverKeenMotd()
        {
            string motd;
            string url;
            long beat;
            if (_keenGuard == null || !_keenGuard.TryRecover(out motd, out url, out beat))
            {
                return;
            }

            var config = KeenConfig();
            if (config == null)
            {
                return; // No config yet: the sidecar stays for the next try.
            }

            string path;
            string text;
            long written;
            var cfgBlank = ReadKeenCfg(config, out path, out text, out written) ? KeenMotdGuard.CfgMotdBlank(text) : null;
            var memoryBlank = (config.MessageOfTheDay ?? string.Empty).Length == 0 && (config.MessageOfTheDayUrl ?? string.Empty).Length == 0;
            var outcome = "kept";
            if (cfgBlank == true && !KeenMotdGuard.BlankIsOurs(written, beat))
            {
                outcome = "owner-blank";
            }
            else if (memoryBlank && cfgBlank != false)
            {
                config.MessageOfTheDay = motd;
                config.MessageOfTheDayUrl = url;
                outcome = "memory";
                if (cfgBlank == true && SaveKeenCfg(config, path, motd, url))
                {
                    outcome = "cfg";
                }
            }

            _keenGuard.Release();
            _worker.Report("keen-motd-recovered", "chars", motd.Length.ToString(System.Globalization.CultureInfo.InvariantCulture),
                "restored", outcome);
        }

        private void BlankKeenMotd()
        {
            var config = KeenConfig();
            if (config == null)
            {
                return;
            }

            var motd = config.MessageOfTheDay ?? string.Empty;
            var url = config.MessageOfTheDayUrl ?? string.Empty;
            if (motd.Length == 0 && url.Length == 0)
            {
                return;
            }

            // Text in memory while blanked is new text from the owner (or a mod): hold that instead.
            var changed = _keenMotdBlanked;
            // Nothing is blanked unless the original is safe on disk first.
            if (_keenGuard == null || !_keenGuard.Hold(motd, url, UnixNowMs()))
            {
                if (!_keenHoldFailedReported)
                {
                    _keenHoldFailedReported = true;
                    _worker.Report("keen-motd-kept", "reason", "sidecar-unwritable");
                }

                if (!changed)
                {
                    return;
                }
            }

            _keenMotd = motd;
            _keenMotdUrl = url;
            _keenMotdBlanked = true;
            config.MessageOfTheDay = string.Empty;
            config.MessageOfTheDayUrl = string.Empty;
            _worker.Report(changed ? "keen-motd-owner-changed" : "keen-motd-blanked",
                "chars", motd.Length.ToString(System.Globalization.CultureInfo.InvariantCulture),
                "url", url.Length > 0 ? "set" : "none");
        }

        /// <summary>
        /// L9-13 #17: every 30 s while blanked, look at Keen's cfg on disk.
        /// A blank Keen saved from Heimdall's blanked memory is repaired; the
        /// owner's own edits stand (<see cref="KeenMotdGuard.Judge"/>).
        /// </summary>
        private void GuardKeenCfg(bool now)
        {
            if (!_keenMotdBlanked || (!now && DateTime.UtcNow < _keenNextCheck))
            {
                return;
            }

            _keenNextCheck = DateTime.UtcNow.AddSeconds(30);
            var config = KeenConfig();
            string path;
            string text;
            long written;
            if (config == null || !ReadKeenCfg(config, out path, out text, out written))
            {
                return;
            }

            var keenWouldWrite = KeenMotdGuard.CfgMotdBlank(text) == true ? KeenWouldWrite(config) : null;
            switch (KeenMotdGuard.Judge(text, keenWouldWrite, _keenMotd, _keenMotdUrl))
            {
                case KeenCfgVerdict.HeimdallBlank:
                    if (SaveKeenCfg(config, path, _keenMotd, _keenMotdUrl))
                    {
                        _worker.Report("keen-motd-repaired");
                    }

                    break;
                case KeenCfgVerdict.OwnerText:
                    string motd;
                    string url;
                    KeenMotdGuard.TryReadCfgMotd(text, out motd, out url);
                    _keenMotd = motd;
                    _keenMotdUrl = url;
                    _worker.Report("keen-motd-owner-changed", "chars", motd.Length.ToString(System.Globalization.CultureInfo.InvariantCulture),
                        "url", url.Length > 0 ? "set" : "none");
                    break;
                case KeenCfgVerdict.OwnerBlank:
                    // The owner emptied it: memory is blank already, and nothing is held any more.
                    _keenMotd = string.Empty;
                    _keenMotdUrl = string.Empty;
                    _keenMotdBlanked = false;
                    _keenGuard.Release();
                    _worker.Report("keen-motd-owner-blanked");
                    return;
            }

            _keenGuard.Hold(_keenMotd, _keenMotdUrl, UnixNowMs()); // the heartbeat
        }

        private static bool ReadKeenCfg(IMyConfigDedicated config, out string path, out string text, out long writtenUnixMs)
        {
            path = null;
            text = null;
            writtenUnixMs = 0;
            try
            {
                path = config.GetFilePath();
                if (string.IsNullOrEmpty(path) || !System.IO.File.Exists(path))
                {
                    return false;
                }

                text = System.IO.File.ReadAllText(path);
                writtenUnixMs = (long)(System.IO.File.GetLastWriteTimeUtc(path) - new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalMilliseconds;
                return true;
            }
            catch (Exception)
            {
                return false;
            }
        }

        /// <summary>What Keen's own Save writes from memory now, made in a temp file; null on error.</summary>
        private string KeenWouldWrite(IMyConfigDedicated config)
        {
            var temporary = _keenGuard.SidecarPath + ".cfg.tmp";
            try
            {
                config.Save(temporary);
                return System.IO.File.ReadAllText(temporary);
            }
            catch (Exception)
            {
                return null;
            }
            finally
            {
                try
                {
                    System.IO.File.Delete(temporary);
                }
                catch (Exception)
                {
                }
            }
        }

        /// <summary>Save Keen's cfg with this text, then put memory back as it was.</summary>
        private static bool SaveKeenCfg(IMyConfigDedicated config, string path, string motd, string url)
        {
            var memoryMotd = config.MessageOfTheDay;
            var memoryUrl = config.MessageOfTheDayUrl;
            try
            {
                config.MessageOfTheDay = motd ?? string.Empty;
                config.MessageOfTheDayUrl = url ?? string.Empty;
                config.Save(path);
                return true;
            }
            catch (Exception)
            {
                return false;
            }
            finally
            {
                config.MessageOfTheDay = memoryMotd;
                config.MessageOfTheDayUrl = memoryUrl;
            }
        }

        private void RestoreKeenMotd()
        {
            if (!_keenMotdBlanked)
            {
                return;
            }

            try
            {
                // Repairs a blank Keen saved, takes the owner's new text, or
                // stops here if the owner emptied it.
                GuardKeenCfg(true);
                if (!_keenMotdBlanked)
                {
                    return;
                }

                _keenMotdBlanked = false;
                var config = KeenConfig();
                if (config != null)
                {
                    config.MessageOfTheDay = _keenMotd ?? string.Empty;
                    config.MessageOfTheDayUrl = _keenMotdUrl ?? string.Empty;
                    if (_keenGuard != null)
                    {
                        _keenGuard.Release();
                    }

                    if (_worker != null)
                    {
                        _worker.Report("keen-motd-restored");
                    }
                }
            }
            catch (Exception)
            {
                // The world is going away; the sidecar puts it back on the next start.
            }
        }
    }
}

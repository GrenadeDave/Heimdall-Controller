using System;
using System.Collections.Generic;
using System.Globalization;
using Heimdall.Sdk;
using HeimdallClient;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// 0.2.0 (POST-RELEASE 0b): the Welcome page and the first-join tour.
    /// <c>welcome.show [join]</c> reads L5-18's slot heimdall.welcome.v1.state
    /// (the owner's welcome and rules text, the owner's switch, and this
    /// player's first-join and tutorial flags); with "join" (sent once by the
    /// client after it spawns) it also says whether to open the panel now.
    /// L5 records the join itself. <c>welcome.tour done|never</c> writes a
    /// finished tour or Don't show again through heimdall.welcome.v1.tutorial
    /// (Skip and a replay write nothing). Both are SDK commands (ranks,
    /// cooldown, audit) like every panel op. The rules are engine-free in
    /// PanelWelcome.cs.
    /// </summary>
    public sealed partial class PanelPlugin
    {
        private void RegisterWelcomeCommands()
        {
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "welcome")
            {
                Usage = "!panel welcome",
                Summary = "The server's welcome and rules text.",
                CooldownSeconds = WelcomeView.CooldownSeconds
            }, Welcome));
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "tour")
            {
                Usage = "!panel tour done|never",
                Summary = "Mark the panel tour as finished (done) or never offer it again (never).",
                CooldownSeconds = WelcomeView.TourCooldownSeconds
            }, Tour));
            _report.Write("welcome-commands", "stateSlot", AppDomain.CurrentDomain.GetData(WelcomeView.Slot) != null ? "present" : "absent",
                "tutorialSlot", AppDomain.CurrentDomain.GetData(WelcomeView.TutorialSlot) != null ? "present" : "absent");
        }

        /// <summary>L5's state for this player; null when the slot is absent or throws (the reader makes that "unavailable").</summary>
        private IDictionary<string, object> WelcomeState(string steam)
        {
            var slot = AppDomain.CurrentDomain.GetData(WelcomeView.Slot) as Func<string, IDictionary<string, object>>;
            if (slot == null)
            {
                return null;
            }

            try
            {
                return slot(steam);
            }
            catch (Exception error)
            {
                _report.Write("step-error", "step", "welcome-state", "error", error.GetType().Name, "message", error.Message);
                return null;
            }
        }

        private void Welcome(CommandContext context)
        {
            bool join;
            if (!WelcomeView.TryJoin(context.Arguments, out join))
            {
                context.Fail("Usage: !panel welcome", "bad-argument");
                return;
            }

            var snapshot = WelcomeView.Read(WelcomeState(context.ActorSteamId.ToString(CultureInfo.InvariantCulture)));
            var open = WelcomeView.ShouldOpen(snapshot, join);
            Keep(context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpWelcome,
                Status = HeimdallPanelMessage.StatusOk,
                Text = WelcomeView.Text(snapshot),
                Meta = WelcomeView.Meta(snapshot, open),
                Columns = WelcomeView.Columns,
                Cells = WelcomeView.Cells(snapshot)
            });
            context.Reply(WelcomeView.ChatText(snapshot), "welcome;state=" + snapshot.State + ";join=" + (join ? "1" : "0") + ";open=" + (open ? "1" : "0")
                + ";tour=" + snapshot.Tour);
        }

        private void Tour(CommandContext context)
        {
            var state = WelcomeView.TourFlag(context.Arguments);
            if (state == null)
            {
                context.Fail("Usage: !panel tour done|never", "bad-argument");
                return;
            }

            var slot = AppDomain.CurrentDomain.GetData(WelcomeView.TutorialSlot) as Func<string, string, bool>;
            var queued = false;
            if (slot != null)
            {
                try
                {
                    queued = slot(context.ActorSteamId.ToString(CultureInfo.InvariantCulture), state);
                }
                catch (Exception error)
                {
                    _report.Write("step-error", "step", "welcome-tutorial", "error", error.GetType().Name, "message", error.Message);
                }
            }

            if (!queued)
            {
                context.Fail("The server could not remember that right now; the tour may be offered again.", "welcome-unavailable");
                return;
            }

            context.Reply(state == "never" ? "The tour will not be offered again. The Tutorial button replays it." : "Tour marked as finished.", "tour;state=" + state);
        }

        private Func<string, IDictionary<string, object>> _labWelcomeSlot;
        private Func<string, string, bool> _labTutorialSlot;
        private IDictionary<string, object> _labWelcome;
        private readonly Dictionary<string, string> _labTutorial = new Dictionary<string, string>();

        /// <summary>
        /// Lab only: kind "welcome" installs stand-ins for L5's two welcome slots.
        /// The state slot answers the entry's "welcome" object, with "tutorial" (and
        /// offerTutorial) following what the tutorial slot was sent; "remove": true
        /// takes both away. Slots the lab did not install (L5's own) are never replaced.
        /// </summary>
        private bool LabWelcomeEntry(string kind, string file, Dictionary<string, object> entry)
        {
            if (kind != "welcome")
            {
                return false;
            }

            var current = AppDomain.CurrentDomain.GetData(WelcomeView.Slot);
            var currentTutorial = AppDomain.CurrentDomain.GetData(WelcomeView.TutorialSlot);
            if (current != null && !ReferenceEquals(current, _labWelcomeSlot) || currentTutorial != null && !ReferenceEquals(currentTutorial, _labTutorialSlot))
            {
                _report.Write("lab-welcome", "file", file, "ok", false, "reason", "slot-taken");
                return true;
            }

            object remove;
            if (entry.TryGetValue("remove", out remove) && remove is bool && (bool)remove)
            {
                AppDomain.CurrentDomain.SetData(WelcomeView.Slot, null);
                AppDomain.CurrentDomain.SetData(WelcomeView.TutorialSlot, null);
                _labWelcomeSlot = null;
                _labTutorialSlot = null;
                _report.Write("lab-welcome", "file", file, "ok", true, "slot", "removed");
                return true;
            }

            object welcome;
            _labWelcome = entry.TryGetValue("welcome", out welcome) ? welcome as IDictionary<string, object> : null;
            _labTutorial.Clear();
            if (_labWelcomeSlot == null)
            {
                _labWelcomeSlot = LabWelcome;
                _labTutorialSlot = LabTutorial;
            }

            AppDomain.CurrentDomain.SetData(WelcomeView.Slot, _labWelcomeSlot);
            AppDomain.CurrentDomain.SetData(WelcomeView.TutorialSlot, _labTutorialSlot);
            _report.Write("lab-welcome", "file", file, "ok", true, "slot", "installed");
            return true;
        }

        private IDictionary<string, object> LabWelcome(string steam)
        {
            var copy = _labWelcome == null ? new Dictionary<string, object>() : new Dictionary<string, object>(_labWelcome);
            string tutorial;
            if (_labTutorial.TryGetValue(steam, out tutorial))
            {
                copy["tutorial"] = tutorial;
                copy["offerTutorial"] = false;
            }

            return copy;
        }

        private bool LabTutorial(string steam, string state)
        {
            _labTutorial[steam] = state;
            return true;
        }
    }
}

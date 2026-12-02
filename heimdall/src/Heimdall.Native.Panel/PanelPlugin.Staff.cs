using System;
using System.Collections.Generic;
using System.Globalization;
using HeimdallClient;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// L7-13: staff tools on the Admin page and the Commands page, on L5-19's
    /// three slots (COMMANDS.md §24). staff.caps and staff.items are answered
    /// here from L5's caches (reads, no audit row). staff.run goes to Commands
    /// with the frame's authenticated sender as the actor; Commands checks the
    /// form, the rank, target protection and the cooldown, writes the audit
    /// row (origin panel-staff) and answers exactly once. The rules are
    /// engine-free in PanelStaff.cs.
    /// </summary>
    public sealed partial class PanelPlugin
    {
        private bool _staffSlotsReported;

        /// <summary>True when the op was a staff op and has been answered or handed to Commands.</summary>
        private bool HandleStaff(Inbound message, uint sequence, string op, string[] args, long admittedAt)
        {
            if (op != HeimdallPanelMessage.OpStaffCaps && op != HeimdallPanelMessage.OpStaffRun && op != HeimdallPanelMessage.OpStaffItems)
            {
                return false;
            }

            if (!_staffSlotsReported)
            {
                _staffSlotsReported = true;
                _report.Write("staff-slots", "caps", Present(StaffWire.CapsSlot), "run", Present(StaffWire.RunSlot), "items", Present(StaffWire.ItemsSlot));
            }

            var actor = message.Sender.ToString(CultureInfo.InvariantCulture);
            if (op == HeimdallPanelMessage.OpStaffCaps)
            {
                _gate.Done(message.Sender);
                IDictionary<string, object> snapshot = null;
                var caps = AppDomain.CurrentDomain.GetData(StaffWire.CapsSlot) as Func<string, IDictionary<string, object>>;
                if (caps != null)
                {
                    try
                    {
                        snapshot = caps(actor);
                    }
                    catch (Exception error)
                    {
                        _report.Write("step-error", "step", "staff-caps", "error", error.GetType().Name, "message", error.Message);
                    }
                }

                var response = StaffWire.Caps(snapshot);
                if (caps == null)
                {
                    response.Meta += ";reason=no-staff-slot";
                }

                Respond(message, sequence, response);
                return true;
            }

            if (op == HeimdallPanelMessage.OpStaffItems)
            {
                _gate.Done(message.Sender);
                var query = StaffWire.ItemQuery(args);
                if (query == null)
                {
                    Respond(message, sequence, new PanelResponse { Op = op, Status = "refused", Text = "Type at least 2 letters to search.", Meta = "reason=bad-argument" });
                    return true;
                }

                IList<IDictionary<string, object>> results = null;
                var items = AppDomain.CurrentDomain.GetData(StaffWire.ItemsSlot) as Func<string, IList<IDictionary<string, object>>>;
                if (items != null)
                {
                    try
                    {
                        results = items(query);
                    }
                    catch (Exception error)
                    {
                        _report.Write("step-error", "step", "staff-items", "error", error.GetType().Name, "message", error.Message);
                    }
                }

                Respond(message, sequence, StaffWire.Items(query, results));
                return true;
            }

            string refusal;
            var request = StaffWire.Run(args, message.Sender, out refusal);
            if (request == null)
            {
                _gate.Done(message.Sender);
                Respond(message, sequence, new PanelResponse { Op = op, Status = "refused", Text = "The panel sent a request the server can't read. Update the mod.", Meta = "reason=" + refusal });
                return true;
            }

            var run = AppDomain.CurrentDomain.GetData(StaffWire.RunSlot) as Func<IDictionary<string, object>, bool>;
            if (run == null)
            {
                _gate.Done(message.Sender);
                Respond(message, sequence, new PanelResponse { Op = op, Status = "unavailable", Text = "This server's Heimdall Commands has no staff tools yet.", Meta = "reason=no-staff-slot" });
                return true;
            }

            var answered = false;
            request["callback"] = (Action<IDictionary<string, object>>)delegate(IDictionary<string, object> result)
            {
                try
                {
                    if (answered)
                    {
                        _report.Write("staff-run-extra-answer", "sender", Id(message.Sender), "sequence", (long)sequence);
                        return;
                    }

                    answered = true;
                    _gate.Done(message.Sender);
                    if (_gate.Expired(op, admittedAt, NowMs()))
                    {
                        _report.Write("request-expired", "sender", Id(message.Sender), "sequence", (long)sequence, "op", op);
                        return;
                    }

                    Respond(message, sequence, StaffWire.RunAnswer(result));
                }
                catch (Exception error)
                {
                    _report.Write("step-error", "step", "staff-run-answer", "error", error.GetType().Name, "message", error.Message);
                }
            };

            bool queued;
            try
            {
                queued = run(request);
            }
            catch (Exception error)
            {
                _report.Write("step-error", "step", "staff-run", "error", error.GetType().Name, "message", error.Message);
                queued = false;
            }

            if (!queued && !answered)
            {
                answered = true;
                _gate.Done(message.Sender);
                Respond(message, sequence, new PanelResponse { Op = op, Status = "busy", Text = "The server is busy; try again.", Meta = "reason=not-queued" });
            }

            return true;
        }

        private static string Present(string slot)
        {
            return AppDomain.CurrentDomain.GetData(slot) != null ? "present" : "absent";
        }
    }
}

// L7-13 offline cross-check of the staff tools against L5-19's shipped code:
// L5's StaffCaps.Compose (the caps slot's snapshot) and StaffForms.Plan (run's
// form check) compiled with the panel plugin's StaffWire and the client mod's
// StaffCaps reader and form logic. No Keen, no Controller.
//
// Build and run: verification\Test-PanelStaffL5.ps1 [-Ref <commit or branch>]
using System;
using System.Collections.Generic;
using Heimdall.Native.Panel;
using HeimdallClient;
using L5 = Heimdall.Native.Commands;

public static class PanelStaffL5Tests
{
    private static int _cases;
    private static int _failures;

    private static void Check(string name, bool ok, string detail)
    {
        _cases++;
        if (!ok) { _failures++; }
        Console.WriteLine((ok ? "pass " : "FAIL ") + name + " " + detail);
    }

    private const string Target = "76561198000000001";

    /// <summary>What the panel's form would hold after a staff member picked the first preset or choice for each field.</summary>
    private static Dictionary<string, string> Fill(HeimdallClient.StaffCommand command, StaffCaps caps, bool optional)
    {
        var values = new Dictionary<string, string>();
        foreach (var arg in command.Args)
        {
            if (!arg.Required && !optional)
            {
                continue;
            }

            string value;
            switch (arg.Kind)
            {
                case "player":
                case "steamId": value = Target; break;
                case "minutes": var m = StaffView.MinutesPresets(arg); value = m.Count > 0 ? m[0].Value : "10"; break;
                case "amount": var a = StaffView.AmountPresets(arg); value = a.Count > 0 ? a[0].Value : "1"; break;
                case "reason": value = StaffView.Reasons[0]; break;
                case "text": value = "Restart in five minutes"; break;
                case "words": value = "spring event"; break;
                case "entity": value = "1001"; break;
                case "item":
                case "choice": value = arg.Choices.Count > 0 ? arg.Choices[0] : string.Empty; break;
                case "rank": value = arg.Choices.Count > 0 ? arg.Choices[0] : caps.Ranks.Count > 0 ? caps.Ranks[0] : "moderator"; break;
                default: value = "x"; break;
            }

            values[arg.Name] = value;
        }

        return values;
    }

    private static PanelResponse ThroughWire(PanelResponse response)
    {
        var bytes = HeimdallPanelMessage.EncodeResponse(7, response);
        uint sequence; PanelResponse decoded;
        return bytes != null && HeimdallPanelMessage.TryDecodeResponse(bytes, out sequence, out decoded) ? decoded : null;
    }

    /// <summary>The panel's request, through its wire and the plugin's StaffWire.Run, then L5's Plan.</summary>
    private static L5.StaffPlan Plan(L5.StaffForm form, HeimdallClient.StaffCommand command, Dictionary<string, string> values, bool confirmed, out string wireError)
    {
        var request = StaffWire.Run(StaffView.RunArgs(command, values, confirmed), 76561198000000009UL, out wireError);
        if (request == null)
        {
            return null;
        }

        return L5.StaffForms.Plan(form, (IDictionary<string, object>)request["args"], (bool)request["confirmed"], id => id.IndexOf('/') > 0);
    }

    public static int Main()
    {
        // The Controller's capabilities answer for an owner: every built-in L5 has a form for, plus help and one plugin command.
        var answer = new List<object>();
        var names = new List<string>(L5.StaffForms.BuiltinNames);
        foreach (var name in names)
        {
            answer.Add(new Dictionary<string, object> { { "name", name }, { "level", "admin" }, { "targetsPlayer", true }, { "reason", "rank-level" } });
        }

        answer.Add(new Dictionary<string, object> { { "name", "help" }, { "level", "player" }, { "targetsPlayer", false }, { "reason", "rank-level" } });
        answer.Add(new Dictionary<string, object> { { "name", "ext.events.start" }, { "level", "moderator" }, { "targetsPlayer", false }, { "reason", "rank-level" } });
        var json = new Dictionary<string, object>
        {
            { "rank", "owner" }, { "base", "owner" }, { "staff", true }, { "ranks", new List<object> { "player", "moderator", "admin" } }, { "commands", answer }
        };
        var give = new List<string> { "Component/SteelPlate", "Ingot/Iron", "Ore/Ice" };
        var plugin = new L5.StaffExtension { Title = "Starts an event.", Usage = "!events start <name>", Form = L5.StaffForms.DefaultExtension("ext.events.start") };
        var snapshot = L5.StaffCaps.Compose(json, "ready", 1764590000000L, n => n == "ext.events.start" ? plugin : null, give);

        var wire = ThroughWire(StaffWire.Caps(snapshot));
        var caps = StaffCaps.Read(wire);
        Check("l5-caps-read", wire != null && wire.Status == "ok" && caps.Ready && caps.Staff && caps.Rank == "owner" && caps.Ranks.Count == 3,
            wire == null ? "did not fit the wire" : wire.Meta + ", " + caps.Commands.Count + " commands, " + wire.Cells.Length + " cells");

        // Every built-in reaches the panel with L5's form: kinds, order, required, confirm.
        var mismatches = new List<string>();
        foreach (var name in names)
        {
            var form = L5.StaffForms.Builtin(name);
            var command = caps.Find(name);
            if (form == null || command == null) { mismatches.Add(name + ":missing"); continue; }
            if (command.Confirm != form.Confirm || command.Args.Count != form.Args.Count || !command.Runnable) { mismatches.Add(name + ":shape"); continue; }
            for (var i = 0; i < form.Args.Count; i++)
            {
                if (command.Args[i].Name != form.Args[i].Name || command.Args[i].Kind != form.Args[i].Kind || command.Args[i].Required != form.Args[i].Required)
                {
                    mismatches.Add(name + ":" + form.Args[i].Name);
                }
            }
        }

        Check("l5-forms-match", mismatches.Count == 0 && names.Count >= 13, names.Count + " built-ins; " + string.Join(",", mismatches.ToArray()));
        var giveCmd = caps.Find("give");
        Check("l5-give-choices", giveCmd != null && giveCmd.Args.Count > 1 && string.Join(",", giveCmd.Args[1].Choices.ToArray()) == "Component/SteelPlate,Ingot/Iron,Ore/Ice", giveCmd == null ? "no give" : string.Join(",", giveCmd.Args[1].Choices.ToArray()));
        Check("l5-help-listed-not-runnable", caps.Find("help") != null && !caps.Find("help").Runnable && caps.Find("help").Group == StaffView.Everyone, "");
        Check("l5-plugin-default-form", caps.Find("ext.events.start") != null && caps.Find("ext.events.start").Group == StaffView.Plugin && caps.Find("ext.events.start").Args.Count == 1
            && caps.Find("ext.events.start").Args[0].Kind == "words", "");

        // Every form the panel can fill (required only, then everything) is accepted by L5's Plan.
        var refused = new List<string>();
        var planned = new List<string>();
        foreach (var command in caps.Commands)
        {
            if (!command.Runnable) { continue; }
            var form = command.Name.StartsWith("ext.", StringComparison.Ordinal) ? plugin.Form : L5.StaffForms.Builtin(command.Name);
            foreach (var optional in new[] { false, true })
            {
                var values = Fill(command, caps, optional);
                var missing = StaffView.Missing(command, values);
                string wireError;
                var plan = Plan(form, command, values, true, out wireError);
                if (missing != null || plan == null || plan.Refused)
                {
                    refused.Add(command.Name + (optional ? "+opt" : "") + ":" + (missing ?? wireError ?? plan.Refusal + "/" + plan.Arg));
                }
                else if (optional)
                {
                    planned.Add("!" + plan.Command + " " + string.Join(" ", plan.Arguments));
                }
            }
        }

        Check("l5-plan-accepts-panel-forms", refused.Count == 0, refused.Count == 0 ? planned.Count + " planned: " + string.Join(" | ", planned.ToArray()) : string.Join(", ", refused.ToArray()));

        // Refusals agree: the panel's own check and L5's Plan refuse the same forms.
        var kick = caps.Find("kick");
        var mute = caps.Find("mute");
        var cases = new List<KeyValuePair<HeimdallClient.StaffCommand, Dictionary<string, string>>>
        {
            new KeyValuePair<HeimdallClient.StaffCommand, Dictionary<string, string>>(kick, new Dictionary<string, string> { { "reason", "Spam" } }),
            new KeyValuePair<HeimdallClient.StaffCommand, Dictionary<string, string>>(mute, new Dictionary<string, string> { { "steamId", Target }, { "reason", "5 warnings" } }),
            new KeyValuePair<HeimdallClient.StaffCommand, Dictionary<string, string>>(mute, new Dictionary<string, string> { { "steamId", Target }, { "minutes", "9999999" } }),
            new KeyValuePair<HeimdallClient.StaffCommand, Dictionary<string, string>>(mute, new Dictionary<string, string> { { "steamId", "abc" } })
        };
        var disagree = new List<string>();
        foreach (var c in cases)
        {
            string wireError;
            var panel = StaffView.Missing(c.Key, c.Value);
            var plan = Plan(L5.StaffForms.Builtin(c.Key.Name), c.Key, c.Value, true, out wireError);
            var l5Refused = plan == null || plan.Refused;
            if ((panel != null) != l5Refused)
            {
                disagree.Add(c.Key.Name + " panel=" + (panel ?? "ok") + " l5=" + (plan == null ? wireError : plan.Refusal + "/" + plan.Arg));
            }
        }

        Check("l5-refusals-agree", disagree.Count == 0, disagree.Count == 0 ? cases.Count + " forms refused by both" : string.Join("; ", disagree.ToArray()));

        // A confirm command without confirmed is refused by L5 (the panel always asks first).
        string error;
        var unconfirmed = Plan(L5.StaffForms.Builtin("kick"), kick, new Dictionary<string, string> { { "player", Target } }, false, out error);
        Check("l5-confirm-required", unconfirmed != null && unconfirmed.Refusal == "confirm-required", unconfirmed == null ? error : unconfirmed.Refusal);

        // Positional plugin fields (§24.5): an empty optional field before a filled one.
        var declared = L5.StaffForms.ParseDeclared(new List<object>
        {
            new Dictionary<string, object> { { "name", "name" }, { "kind", "text" }, { "label", "Name" }, { "required", false } },
            new Dictionary<string, object> { { "name", "minutes" }, { "kind", "minutes" }, { "label", "Minutes" }, { "required", false }, { "min", 1L }, { "max", 60L } }
        });
        var positional = new L5.StaffExtension { Title = "t", Usage = "u", Form = L5.StaffForms.DefaultExtension("ext.events.timer") };
        positional.Form.Args.Clear();
        positional.Form.Args.AddRange(declared);
        var json2 = new Dictionary<string, object> { { "rank", "owner" }, { "base", "owner" }, { "staff", true }, { "ranks", new List<object>() },
            { "commands", new List<object> { new Dictionary<string, object> { { "name", "ext.events.timer" }, { "level", "moderator" } } } } };
        var caps2 = StaffCaps.Read(ThroughWire(StaffWire.Caps(L5.StaffCaps.Compose(json2, "ready", 1L, n => positional, null))));
        var timer = caps2.Find("ext.events.timer");
        var gap = new Dictionary<string, string> { { "minutes", "5" } };
        var gapPlan = timer == null ? null : Plan(positional.Form, timer, gap, true, out error);
        Check("l5-positional-agrees", timer != null && StaffView.Missing(timer, gap) != null && gapPlan != null && gapPlan.Refused && gapPlan.Arg == "name",
            timer == null ? "no timer" : (StaffView.Missing(timer, gap) ?? "panel ok") + " / " + (gapPlan == null ? error : gapPlan.Refusal + "/" + gapPlan.Arg));

        // L9-14 #6: Teleport through the staff run. goto declares player* first (PanelPlugin.Admin.cs), so L5's Plan
        // sends that player as the authorize targetSubject and the Controller's target protection applies.
        var gotoForm = L5.StaffForms.ParseDeclared(new List<object> { new Dictionary<string, object> { { "name", "player" }, { "kind", "player" }, { "label", "Player" }, { "required", true } } });
        var gotoExt = new L5.StaffExtension { Title = "t", Usage = "!panel goto <steamId>", Form = L5.StaffForms.DefaultExtension("ext.panel.goto") };
        gotoExt.Form.Args.Clear();
        gotoExt.Form.Args.AddRange(gotoForm);
        var json3 = new Dictionary<string, object> { { "rank", "moderator" }, { "base", "moderator" }, { "staff", true }, { "ranks", new List<object>() },
            { "commands", new List<object> { new Dictionary<string, object> { { "name", "ext.panel.goto" }, { "level", "moderator" } } } } };
        var caps3 = StaffCaps.Read(ThroughWire(StaffWire.Caps(L5.StaffCaps.Compose(json3, "ready", 1L, n => gotoExt, null))));
        var teleport = caps3.Find("ext.panel.goto");
        var gotoPlan = teleport == null ? null : Plan(gotoExt.Form, teleport, new Dictionary<string, string> { { "player", Target } }, true, out error);
        Check("l5-goto-sends-target", teleport != null && teleport.TargetsPlayer && StaffView.PlayerArg(teleport) != null && gotoPlan != null && !gotoPlan.Refused && gotoPlan.TargetSubject == Target,
            gotoPlan == null ? "no plan" : "targetSubject=" + gotoPlan.TargetSubject + " args=" + string.Join(" ", gotoPlan.Arguments));

        Console.WriteLine((_failures == 0 ? "PASS " : "FAIL ") + (_cases - _failures) + "/" + _cases);
        return _failures == 0 ? 0 : 1;
    }
}

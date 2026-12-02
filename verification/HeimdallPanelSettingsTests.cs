using System.Collections.Generic;
using System.Web.Script.Serialization;
using Heimdall.Native.Commands;

/// <summary>
/// Offline proof for L5-11: the panel's Fix and Games switches from the Controller's
/// <c>panel</c> settings key. A missing key is the defaults, a good value is used, and a
/// bad value keeps the last good one.
/// </summary>
internal static partial class CommandsTests
{
    private static CommandSettings PanelFrom(string json, CommandSettings previous)
    {
        return CommandSettings.Parse(new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(json), previous);
    }

    private static bool Switches(PanelSettings panel, bool fix, bool games, string source)
    {
        return panel != null && panel.FixEnabled == fix && panel.GamesEnabled == games && panel.Source == source;
    }

    private static void PanelSettingsChecks()
    {
        // Missing: the defaults, with or without a previous value.
        Check("panel-default", Switches(PanelSettings.Default, true, false, "default") && Switches(new CommandSettings().Panel, true, false, "default"));
        Check("panel-missing-key", Switches(PanelFrom("{\"votes\":{}}", null).Panel, true, false, "default"));
        var good = PanelFrom("{\"panel\":{\"fixEnabled\":false,\"gamesEnabled\":true}}", null);
        Check("panel-missing-key-after-good", Switches(PanelFrom("{}", good).Panel, true, false, "default"), "a removed key is the defaults again");
        Check("panel-null-key", Switches(PanelFrom("{\"panel\":null}", good).Panel, true, false, "default"));

        // Good values.
        Check("panel-good", Switches(good.Panel, false, true, "controller"), good.Panel.Describe());
        Check("panel-good-partial", Switches(PanelFrom("{\"panel\":{\"gamesEnabled\":true}}", null).Panel, true, true, "controller")
            && Switches(PanelFrom("{\"panel\":{}}", good).Panel, true, false, "controller"));

        // Bad values keep the last good one (and the defaults when there is none).
        foreach (var bad in new[]
        {
            "{\"panel\":true}",
            "{\"panel\":\"on\"}",
            "{\"panel\":[1]}",
            "{\"panel\":{\"fixEnabled\":\"false\"}}",
            "{\"panel\":{\"gamesEnabled\":1}}",
            "{\"panel\":{\"fixEnabled\":null}}",
        })
        {
            Check("panel-bad-keeps-last-good " + bad, Switches(PanelFrom(bad, good).Panel, false, true, "kept"), PanelFrom(bad, good).Panel.Describe());
            Check("panel-bad-without-previous " + bad, Switches(PanelFrom(bad, null).Panel, true, false, "kept"));
        }

        // Forward compatibility: fields this build doesn't know are ignored, whatever their shape.
        var future = PanelFrom("{\"panel\":{\"fixEnabled\":false,\"gamesEnabled\":true,\"extra\":true,\"theme\":{\"accent\":\"#fff\"},\"later\":[1,2]}}", null);
        Check("panel-unknown-fields-ignored", Switches(future.Panel, false, true, "controller") && future.Panel.ToDictionary().Count == 4, future.Panel.Describe());
        Check("panel-unknown-field-does-not-hide-a-bad-known-one", Switches(PanelFrom("{\"panel\":{\"extra\":1,\"fixEnabled\":\"no\"}}", good).Panel, false, true, "kept"));

        // A kept value is still the last good value next time.
        var kept = PanelFrom("{\"panel\":{\"fixEnabled\":7}}", good);
        Check("panel-kept-chains", Switches(PanelFrom("{\"panel\":\"x\"}", kept).Panel, false, true, "kept"));

        // The slot's answer: a fresh dictionary with exactly the two switches.
        var first = good.Panel.ToDictionary();
        first["fixEnabled"] = true;
        var second = good.Panel.ToDictionary();
        Check("panel-slot-shape", second.Count == 4 && (bool)second["fixEnabled"] == false && (bool)second["gamesEnabled"] == true
            && second["spawn"] == null && second["keepLimitHours"] == null);

        // L7-07b: spawn {x,y,z} and keepLimitHours, both optional; missing or null is unset.
        var full = PanelFrom("{\"panel\":{\"fixEnabled\":true,\"gamesEnabled\":false,\"spawn\":{\"x\":1.5,\"y\":-2,\"z\":1e6},\"keepLimitHours\":48}}", null);
        Check("panel-spawn-and-limit-good", full.Panel.Source == "controller" && full.Panel.Spawn != null
            && full.Panel.Spawn[0] == 1.5 && full.Panel.Spawn[1] == -2 && full.Panel.Spawn[2] == 1e6 && full.Panel.KeepLimitHours == 48, full.Panel.Describe());
        var slot = full.Panel.ToDictionary();
        var slotSpawn = slot["spawn"] as double[];
        Check("panel-spawn-and-limit-slot", slotSpawn != null && slotSpawn.Length == 3 && slotSpawn[2] == 1e6 && slot["keepLimitHours"] is double && (double)slot["keepLimitHours"] == 48);
        slotSpawn[0] = 99;
        Check("panel-slot-spawn-is-a-copy", full.Panel.Spawn[0] == 1.5 && ((double[])full.Panel.ToDictionary()["spawn"])[0] == 1.5);
        Check("panel-limit-edges", PanelFrom("{\"panel\":{\"keepLimitHours\":0}}", null).Panel.KeepLimitHours == 0
            && PanelFrom("{\"panel\":{\"keepLimitHours\":168}}", null).Panel.KeepLimitHours == 168);
        // L7-10: a stored whole number above 168 is read as 168, keeping the other switches.
        var clamped = PanelFrom("{\"panel\":{\"gamesEnabled\":true,\"keepLimitHours\":500}}", null).Panel;
        Check("panel-limit-over-168-is-168", clamped.Source == "controller" && clamped.KeepLimitHours == 168 && clamped.GamesEnabled
            && PanelFrom("{\"panel\":{\"keepLimitHours\":8760}}", null).Panel.KeepLimitHours == 168, clamped.Describe());
        var nulls = PanelFrom("{\"panel\":{\"fixEnabled\":false,\"spawn\":null,\"keepLimitHours\":null}}", full);
        Check("panel-spawn-and-limit-null", nulls.Panel.Source == "controller" && !nulls.Panel.FixEnabled && nulls.Panel.Spawn == null && !nulls.Panel.KeepLimitHours.HasValue);
        var missing = PanelFrom("{\"panel\":{\"gamesEnabled\":true}}", full);
        Check("panel-spawn-and-limit-missing", missing.Panel.Source == "controller" && missing.Panel.Spawn == null && !missing.Panel.KeepLimitHours.HasValue);
        foreach (var bad in new[]
        {
            "{\"panel\":{\"spawn\":{\"x\":1,\"y\":2}}}",
            "{\"panel\":{\"spawn\":{\"x\":1,\"y\":2,\"z\":3,\"w\":4}}}",
            "{\"panel\":{\"spawn\":{\"x\":1,\"y\":\"2\",\"z\":3}}}",
            "{\"panel\":{\"spawn\":{\"x\":1,\"y\":null,\"z\":3}}}",
            "{\"panel\":{\"spawn\":[1,2,3]}}",
            "{\"panel\":{\"spawn\":\"1 2 3\"}}",
            "{\"panel\":{\"keepLimitHours\":-1}}",
            "{\"panel\":{\"keepLimitHours\":8760.5}}",
            "{\"panel\":{\"keepLimitHours\":0.5}}",
            "{\"panel\":{\"keepLimitHours\":\"48\"}}",
            "{\"panel\":{\"keepLimitHours\":true}}",
        })
        {
            var kept2 = PanelFrom(bad, full).Panel;
            Check("panel-new-field-bad-keeps-last-good " + bad, kept2.Source == "kept" && kept2.SameSwitches(full.Panel) && kept2.Spawn != null && kept2.KeepLimitHours == 48, kept2.Describe());
        }

        Check("panel-change-includes-new-fields", !full.Panel.SameSwitches(missing.Panel) && !full.Panel.SameSwitches(PanelFrom("{\"panel\":{\"spawn\":{\"x\":1.5,\"y\":-2,\"z\":1e6},\"keepLimitHours\":47}}", null).Panel)
            && full.Panel.SameSwitches(PanelFrom("{\"panel\":{\"spawn\":{\"x\":1.5,\"y\":-2,\"z\":1e6},\"keepLimitHours\":48}}", null).Panel));
        Check("panel-same-switches", good.Panel.SameSwitches(kept.Panel) && !good.Panel.SameSwitches(PanelSettings.Default) && !good.Panel.SameSwitches(null));

        // The other settings are unaffected by a bad panel value.
        var mixed = PanelFrom("{\"panel\":42,\"votes\":{\"enabled\":false}}", good);
        Check("panel-bad-does-not-spoil-others", !mixed.VotesEnabled && Switches(mixed.Panel, false, true, "kept"));
    }
}

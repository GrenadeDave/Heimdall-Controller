using System;
using System.Collections.Generic;
using Heimdall.Native.Backup;

/// <summary>
/// Offline proof for the node's cleanup exemption check (L2-26, BACKUP-SCHEDULES.md section 7).
/// The pattern table is the same as the Controller's tests/cleanup_exemptions.rs.
/// </summary>
internal static class ExemptionTests
{
    private static int _failures;
    private static int _checks;

    private static void Check(string name, bool condition, string detail)
    {
        _checks++;
        if (!condition) _failures++;
        Console.WriteLine((condition ? "pass " : "fail ") + name + (string.IsNullOrEmpty(detail) ? string.Empty : " detail=" + detail));
    }

    private static ExemptionMember M(string id, string name, params string[] tags)
    {
        return new ExemptionMember { GridId = id, Name = name, FactionTags = tags == null ? null : new List<string>(tags), Npc = true };
    }

    /// <summary>L2-28: a player's grid, which never counts for an exemption.</summary>
    private static ExemptionMember P(string id, string name, params string[] tags)
    {
        ExemptionMember m = M(id, name, tags);
        m.Npc = false;
        return m;
    }

    private static string Hold(string[] factions, string[] names, params ExemptionMember[] members)
    {
        string member, detail;
        string code = Exemptions.Hold(new List<string>(factions), new List<string>(names), new List<ExemptionMember>(members), out member, out detail);
        return code == null ? "none" : code + "@" + member + ":" + detail;
    }

    private static int Main()
    {
        object[][] patterns =
        {
            new object[] { "Trade Hub*", "Trade Hub", true },
            new object[] { "Trade Hub*", "trade hub north", true },
            new object[] { "Trade Hub*", "Old Trade Hub", false },
            new object[] { "*[keep]*", "Miner [KEEP] 2", true },
            new object[] { "*[keep]*", "Miner keep", false },
            new object[] { "Event Arena", "event arena", true },
            new object[] { "Event Arena", "Event Arena 2", false },
            new object[] { "Ship ?", "Ship 7", true },
            new object[] { "Ship ?", "Ship 12", false },
            new object[] { "Ship ?", "Ship ", false },
            new object[] { "a*b*c", "aXXbYYc", true },
            new object[] { "a*b*c", "aXXbYY", false },
            new object[] { "*a", "banana", true },
            new object[] { "**x", "x", true },
            new object[] { "Base.1", "Base.1", true },
            new object[] { "Base.1", "BaseX1", false },
            new object[] { "Ålesund*", "ålesund port", true },
        };
        foreach (object[] row in patterns)
        {
            bool got = Exemptions.Matches((string)row[0], (string)row[1]);
            Check("glob " + row[0] + " ~ " + row[1], got == (bool)row[2], got.ToString());
        }

        string[] none = new string[0];
        string got2 = Hold(new[] { "SPRT" }, new[] { "Trade Hub*" }, M("1", "Hauler"), M("2", "Tug", "sprt"));
        Check("faction-holds-group", got2 == "exempt-faction@2:sprt", got2);
        got2 = Hold(new[] { "SPRT" }, new[] { "Trade Hub*" }, M("3", "Trade Hub East", "XYZ"));
        Check("name-holds-group", got2 == "exempt-grid-name@3:Trade Hub*", got2);
        got2 = Hold(new[] { "SPRT" }, new[] { "Trade Hub*" }, M("4", "Wreck", "XYZ"));
        Check("no-match", got2 == "none", got2);
        got2 = Hold(none, none, M("5", null, null));
        Check("no-lists-no-check", got2 == "none", got2);
        got2 = Hold(new[] { "SPRT" }, none, M("6", null, null));
        Check("unknown-tags-hold", got2 == "exemption-unknown@6:factionTags", got2);
        got2 = Hold(new[] { "SPRT" }, none, M("7", null));
        Check("unknown-name-ignored-without-name-list", got2 == "none", got2);
        got2 = Hold(none, new[] { "Hub*" }, M("8", null));
        Check("unknown-name-holds", got2 == "exemption-unknown@8:name", got2);
        got2 = Hold(none, new[] { "Hub*" }, M("9", null, null), M("10", "Hub 1"));
        Check("match-wins-over-unknown", got2 == "exempt-grid-name@10:Hub*", got2);

        // L2-28 (L9-13 #7, #8): a player's grid never shields anything, by name or tag,
        // and a player's missing field doesn't hold either.
        got2 = Hold(new[] { "SPRT" }, new[] { "*[keep]*" }, P("11", "x [keep]"), P("12", "Spam"));
        Check("player-name-never-shields", got2 == "none", got2);
        got2 = Hold(new[] { "SPRT" }, none, P("13", "Tug", "SPRT"));
        Check("player-tag-never-shields", got2 == "none", got2);
        got2 = Hold(new[] { "SPRT" }, new[] { "Hub*" }, P("14", null, null));
        Check("player-unknown-never-holds", got2 == "none", got2);
        got2 = Hold(none, new[] { "*[keep]*" }, P("15", "x [keep]"), M("16", "Base [keep]"));
        Check("npc-member-still-holds", got2 == "exempt-grid-name@16:*[keep]*", got2);

        Console.WriteLine("exemption-tests checks=" + _checks + " failures=" + _failures);
        return _failures == 0 ? 0 : 1;
    }
}

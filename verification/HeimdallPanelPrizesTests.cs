using System;
using System.Collections;
using System.Collections.Generic;
using Heimdall.Native.Arcade;
using Heimdall.Native.Panel;

/// <summary>
/// L7-12 (L8 A3): offline cross-check of the Games page prize line. L8's shipped
/// WalletCache and GamesList build the wallet snapshot (the real producer of
/// heimdall.arcade.v1.wallet) from a stubbed node games reply; L7's shipped
/// GamesView reads it (the real consumer). No Keen, no Controller.
/// </summary>
public static class HeimdallPanelPrizesTests
{
    private const string Player = "76561198000000721";
    private static int _failed;
    private static int _passed;

    private static void Check(string name, bool ok, string detail)
    {
        if (ok) { _passed++; } else { _failed++; }
        Console.WriteLine((ok ? "pass " : "FAIL ") + name + " " + detail);
    }

    private static IDictionary<string, object> Snapshot(object prizes, bool withReply)
    {
        var cache = new WalletCache
        {
            Background = delegate(Action work) { work(); },
            Banking = delegate { return "open"; },
            Fetch = delegate(string steam)
            {
                var wallet = new Dictionary<string, object>
                {
                    { "steamId", steam }, { "balance", 120L }, { "buyPrice", 1000L }, { "sellPrice", 900L }, { "buyingEnabled", true }
                };
                return new KeyValuePair<Dictionary<string, object>, IList>(wallet, new ArrayList());
            }
        };
        cache.Games = new GamesList();
        if (withReply)
        {
            cache.Games.FetchReply = delegate
            {
                var game = new Dictionary<string, object> { { "id", "towerdrop" }, { "title", "Tower Drop" }, { "category", "skill" }, { "players", "1" }, { "state", "open" } };
                var reply = new Dictionary<string, object> { { "games", new ArrayList { game } } };
                if (prizes != null)
                {
                    reply["prizesThisWeek"] = prizes;
                }

                return reply;
            };
        }
        else
        {
            cache.Games.Fetch = delegate { return new ArrayList(); };
        }

        return cache.Get(Player);
    }

    public static int Main()
    {
        foreach (var c in new[]
        {
            new object[] { "on", (object)true, true, "on" },
            new object[] { "off", (object)false, true, "off" },
            new object[] { "absent", null, true, "" },
            new object[] { "not-a-bool", (object)"yes", true, "" },
            new object[] { "older-arcade", null, false, "" }
        })
        {
            var snapshot = Snapshot(c[1], (bool)c[2]);
            var view = GamesView.Read(snapshot);
            var meta = GamesView.Meta(view);
            var expected = (string)c[3];
            var metaOk = expected.Length == 0 ? !meta.Contains(";prizes=") : meta.Contains(";prizes=" + expected);
            Check("prizes-" + (string)c[0], (string)snapshot["state"] == "ready" && view.Prizes == expected && metaOk,
                "state=" + snapshot["state"] + " field=" + (snapshot.ContainsKey("prizesThisWeek") ? snapshot["prizesThisWeek"].ToString() : "absent")
                + " prizes='" + view.Prizes + "' meta=" + meta);
        }

        Console.WriteLine((_failed == 0 ? "PASS " : "FAIL ") + _passed + "/" + (_passed + _failed));
        return _failed == 0 ? 0 : 1;
    }
}

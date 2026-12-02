using System;
using System.Collections.Generic;
using System.Web.Script.Serialization;
using Heimdall.Native.Destination;

// L1-11: offline checks of the restart lobby's plugin-side book (LobbyBook.cs
// as shipped). Exit 0 when every check passes.
internal static class HeimdallLobbyBookTests
{
    private static int _failed;
    private static int _passed;

    private static void Check(bool condition, string name)
    {
        if (condition)
        {
            _passed++;
        }
        else
        {
            _failed++;
            Console.WriteLine("FAIL " + name);
        }
    }

    private static Dictionary<string, object> Json(string text)
    {
        return new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(text);
    }

    private static int Main()
    {
        var orders = LobbyBook.Parse(Json(
            "{\"schema\":\"heimdall.lobby-orders.v1\",\"node\":\"home\",\"active\":true," +
            "\"moves\":[" +
            "{\"order\":\"7\",\"steamId\":\"76561198000000101\",\"address\":\"127.0.0.1:27118\",\"kind\":\"to-lobby\"}," +
            "{\"order\":\"8\",\"steamId\":\"0\",\"address\":\"127.0.0.1:27118\",\"kind\":\"to-lobby\"}," +
            "{\"order\":\"9\",\"steamId\":\"76561198000000102\",\"address\":\"127.0.0.1:27118;x\",\"kind\":\"to-lobby\"}," +
            "{\"order\":\"x\",\"steamId\":\"76561198000000103\",\"address\":\"127.0.0.1:27118\",\"kind\":\"to-lobby\"}," +
            "{\"order\":\"10\",\"steamId\":\"76561198000000104\",\"address\":\"127.0.0.1:27118\",\"kind\":\"teleport\"}]," +
            "\"notices\":[{\"steamId\":\"76561198000000101\",\"state\":\"held\",\"text\":\"Your server\\u0007 is restarting\"}," +
            "{\"steamId\":\"76561198000000105\",\"state\":\"held\",\"text\":\"\"}]}"));
        Check(orders != null && orders.Active, "parses an orders document");
        Check(orders != null && orders.Moves.Count == 1 && orders.Moves[0].Order == "7" &&
              orders.Moves[0].SteamId == 76561198000000101UL, "keeps only valid moves");
        Check(orders != null && orders.Notices.Count == 1 && orders.Notices[0].Text == "Your server is restarting",
              "drops empty notices and control characters");
        Check(LobbyBook.Parse(Json("{\"schema\":\"other\"}")) == null, "refuses another schema");
        Check(LobbyBook.Parse(null) == null, "refuses nothing");
        Check(LobbyBook.Parse(Json("{\"schema\":\"heimdall.lobby-orders.v1\",\"moves\":\"no\"}")).Moves.Count == 0,
              "a non-list moves field is empty");

        var book = new LobbyBook();
        Check(book.FirstTime("7"), "first sight sends");
        Check(!book.FirstTime("7"), "a repeated poll does not send again");
        Check(!book.FirstTime(""), "an empty order never sends");

        var now = new DateTime(2026, 11, 29, 0, 0, 0, DateTimeKind.Utc);
        Check(book.Due(1, "held", now) == NoticeAction.NotifyAndChat, "first notice also chats");
        Check(book.Due(1, "held", now.AddSeconds(3)) == NoticeAction.None, "notices are paced");
        Check(book.Due(1, "held", now.AddSeconds(9)) == NoticeAction.Notify, "the notice repeats");
        Check(book.Due(1, "returning", now.AddSeconds(10)) == NoticeAction.NotifyAndChat, "a new state chats");
        book.Keep(new HashSet<ulong>());
        Check(book.Due(1, "returning", now.AddSeconds(11)) == NoticeAction.NotifyAndChat, "forgotten players start over");

        var body = Json(LobbyBook.AckBody(new List<KeyValuePair<string, bool>>
        {
            new KeyValuePair<string, bool>("7", true),
            new KeyValuePair<string, bool>("9", false)
        }));
        var list = body["orders"] as System.Collections.ArrayList;
        Check((string)body["schema"] == "heimdall.lobby-ack.v1" && list != null && list.Count == 2, "ack body shape");
        Check(list != null && (bool)((Dictionary<string, object>)list[1])["sent"] == false, "ack keeps sent=false");

        var long_ = new string('a', 1000);
        Check(LobbyBook.Clean(long_).Length == LobbyBook.MaxTextChars, "notice text is capped");

        Console.WriteLine("lobby-book-tests passed=" + _passed + " failed=" + _failed);
        return _failed == 0 ? 0 : 1;
    }
}

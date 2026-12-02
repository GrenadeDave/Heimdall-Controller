using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Threading;
using Heimdall.Native.Arcade;
using Heimdall.Native.Destination;

// L8 A1 offline proof: the node's banking lane (Heimdall.Native.Arcade/ArcadeCore.cs,
// compiled as shipped) against the real Rust Controller, with a fake world
// (credits + bank_seq) and fake saves. A "crash" drops the lane and reloads
// the world from its last save; a new bridge session is the new boot.
//
// usage: HeimdallArcadeTests <summary.json> [--controller <url> --operator-token-file <path>]
public static class HeimdallArcadeTests
{
    private static int _passed;
    private static int _failed;
    private static readonly List<string> Lines = new List<string>();

    private sealed class FakeBank : IBank
    {
        public readonly Dictionary<long, long> Credits = new Dictionary<long, long>();
        public bool Refuse;

        public bool TryGetBalance(long identity, out long balance)
        {
            return Credits.TryGetValue(identity, out balance);
        }

        public bool Change(long identity, long delta)
        {
            if (Refuse || !Credits.ContainsKey(identity))
            {
                return false;
            }

            Credits[identity] += delta;
            return true;
        }
    }

    private sealed class FakeSeq : IWorldSeq
    {
        public long Seq;

        public long Read()
        {
            return Seq;
        }

        public void Write(long seq)
        {
            Seq = seq;
        }
    }

    private sealed class World
    {
        public FakeBank Bank = new FakeBank();
        public FakeSeq Seq = new FakeSeq();

        public World Copy()
        {
            var copy = new World();
            foreach (var pair in Bank.Credits)
            {
                copy.Bank.Credits[pair.Key] = pair.Value;
            }

            copy.Seq.Seq = Seq.Seq;
            return copy;
        }
    }

    private static void Check(string name, bool ok, string detail)
    {
        if (ok)
        {
            _passed++;
        }
        else
        {
            _failed++;
        }

        var line = (ok ? "pass " : "FAIL ") + name + (string.IsNullOrEmpty(detail) ? string.Empty : " :: " + detail);
        Lines.Add(line);
        Console.WriteLine(line);
    }

    public static int Main(string[] args)
    {
        var summary = args.Length > 0 ? args[0] : "arcade-tests.json";
        string controller = null;
        string tokenFile = null;
        for (var i = 1; i + 1 < args.Length; i += 2)
        {
            if (args[i] == "--controller") controller = args[i + 1];
            if (args[i] == "--operator-token-file") tokenFile = args[i + 1];
        }

        Units();
        if (controller != null)
        {
            try
            {
                Live(controller, File.ReadAllText(tokenFile).Trim());
            }
            catch (Exception error)
            {
                Check("live-run", false, error.ToString());
            }
        }

        var text = new StringBuilder("{\"schema\":\"heimdall.arcade-tests.v1\",\"passed\":").Append(_passed).Append(",\"failed\":").Append(_failed)
            .Append(",\"live\":").Append(controller != null ? "true" : "false").Append(",\"lines\":[");
        for (var i = 0; i < Lines.Count; i++)
        {
            text.Append(i == 0 ? string.Empty : ",").Append('"').Append(Lines[i].Replace("\\", "\\\\").Replace("\"", "'")).Append('"');
        }

        text.Append("]}");
        File.WriteAllText(summary, text.ToString());
        Console.WriteLine("arcade-tests passed=" + _passed + " failed=" + _failed);
        return _failed == 0 ? 0 : 1;
    }

    private static void Units()
    {
        SnakeRunsUnit();
        RunFlagsUnit();
        // The wallet text, switched on and off (A1.5: off said "gift is waiting").
        var on = new Dictionary<string, object> { { "enabled", true }, { "bonus", 0 }, { "cashable", 0 }, { "giftClaimedToday", false }, { "buyRateSc", 1000 }, { "sellRateSc", 800 } };
        var onText = ArcadeText.Wallet(on);
        Check("wallet-text-on", onText == "Tokens: 0 free, 0 bought. Today's gift is waiting: !arcade gift\nBuy 1,000 SC, cash out 800 SC per token.", onText);
        var off = new Dictionary<string, object> { { "enabled", false }, { "bonus", 15 }, { "cashable", 2 }, { "giftClaimedToday", false }, { "buyRateSc", 1000 }, { "sellRateSc", 800 } };
        var offText = ArcadeText.Wallet(off);
        Check("wallet-text-off", offText == "The arcade is switched off on this cluster.\nTokens: 15 free, 2 bought.", offText);
        Check("checkpoint-incomplete", CheckpointSeq.Parse("<MyObjectBuilder_Checkpoint>") == -1, null);
        Check("checkpoint-no-variable", CheckpointSeq.Parse("<x/></MyObjectBuilder_Checkpoint>") == 0, null);
        var sbc = "<MyObjectBuilder_Checkpoint><ScriptManagerData><variables><dictionary><item><Key>other</Key><Value xsi:type=\"xsd:string\">9</Value></item>" +
                  "<item><Key>heimdall.arcade.bank_seq</Key><Value xsi:type=\"xsd:string\">42</Value></item></dictionary></variables></ScriptManagerData></MyObjectBuilder_Checkpoint>";
        Check("checkpoint-value", CheckpointSeq.Parse(sbc) == 42, CheckpointSeq.Parse(sbc).ToString(CultureInfo.InvariantCulture));

        var world = new World();
        world.Bank.Credits[7] = 3000;
        var buy = new Ticket { Seq = 1, Kind = "buy", Identity = 7, Tokens = 5, CreditDelta = -5000 };
        var refused = TicketApplier.Apply(buy, world.Bank, world.Seq);
        Check("apply-buy-short-refused", !refused.Done && refused.Reason == "not-enough-credits" && world.Seq.Seq == 0 && world.Bank.Credits[7] == 3000, refused.Reason);
        buy.Reapply = true;
        var partial = TicketApplier.Apply(buy, world.Bank, world.Seq);
        Check("apply-reapply-takes-what-is-there", partial.Done && partial.CreditsMoved == 3000 && world.Bank.Credits[7] == 0 && world.Seq.Seq == 1, partial.CreditsMoved.ToString(CultureInfo.InvariantCulture));
        var twice = TicketApplier.Apply(buy, world.Bank, world.Seq);
        Check("apply-never-twice", twice.Reason == "already-applied" && world.Bank.Credits[7] == 0, twice.Reason);
        var sell = new Ticket { Seq = 2, Kind = "sell", Identity = 7, Tokens = 1, CreditDelta = 800 };
        var paid = TicketApplier.Apply(sell, world.Bank, world.Seq);
        Check("apply-sell", paid.Done && world.Bank.Credits[7] == 800 && world.Seq.Seq == 2, null);
        var none = TicketApplier.Apply(new Ticket { Seq = 3, Kind = "sell", Identity = 99, CreditDelta = 800 }, world.Bank, world.Seq);
        Check("apply-no-account", !none.Done && none.Reason == "no-account" && world.Seq.Seq == 2, none.Reason);
        world.Bank.Refuse = true;
        var bankRefused = TicketApplier.Apply(new Ticket { Seq = 3, Kind = "sell", Identity = 7, CreditDelta = 800 }, world.Bank, world.Seq);
        Check("apply-bank-refused-leaves-world", !bankRefused.Done && world.Seq.Seq == 2, bankRefused.Reason);
        WalletSlot();
    }

    /// <summary>L7's snapshot slot: never blocks, loading then ready, invalidation, history balanceAfter.</summary>
    private static void WalletSlot()
    {
        var fetches = 0;
        var queued = new List<Action>();
        long now = 1000000;
        var cache = new WalletCache();
        cache.Background = delegate(Action work) { queued.Add(work); };
        cache.NowMs = delegate { return now; };
        cache.Banking = delegate { return "open"; };
        cache.Fetch = delegate(string steam)
        {
            fetches++;
            var wallet = new Dictionary<string, object>
            {
                { "bonus", 15L }, { "cashable", 40L }, { "arriving", 3L }, { "held", 0L }, { "debtCredits", 0L },
                { "buyRateSc", 1000L }, { "sellRateSc", 800L }, { "buyingEnabled", true }, { "giftClaimedToday", true },
                { "dailyGift", 15L }, { "freeCap", 100L },
                { "notices", new object[] { new Dictionary<string, object> { { "seq", 1L }, { "text", "hello" } } } }
            };
            var history = new System.Collections.ArrayList
            {
                new Dictionary<string, object> { { "kind", "buy.pending" }, { "atUnixMs", 3L }, { "bonus", 0L }, { "cashable", 0L }, { "arriving", 3L } },
                new Dictionary<string, object> { { "kind", "sell.hold" }, { "atUnixMs", 2L }, { "bonus", 0L }, { "cashable", -10L }, { "arriving", 0L } },
                new Dictionary<string, object> { { "kind", "grant.daily" }, { "atUnixMs", 1L }, { "bonus", 15L }, { "cashable", 0L }, { "arriving", 0L } }
            };
            return new KeyValuePair<Dictionary<string, object>, System.Collections.IList>(wallet, history);
        };
        var steamId = "76561198000000042";
        var first = cache.Get(steamId);
        Check("slot-first-read-loading", (string)first["state"] == "loading" && queued.Count == 1 && fetches == 0, (string)first["state"]);
        cache.Get(steamId);
        Check("slot-one-fetch-in-flight", queued.Count == 1, queued.Count.ToString(CultureInfo.InvariantCulture));
        queued[0]();
        queued.Clear();
        var ready = cache.Get(steamId);
        var rows = (object[])ready["history"];
        var newest = (Dictionary<string, object>)rows[0];
        var oldest = (Dictionary<string, object>)rows[2];
        Check("slot-ready", (string)ready["state"] == "ready" && (long)ready["balance"] == 58 && (long)ready["buyPrice"] == 1000 && (string)ready["banking"] == "open" && queued.Count == 0,
            ready["balance"].ToString());
        Check("slot-history-balance-after", rows.Length == 3 && (long)newest["balanceAfter"] == 58 && (long)newest["amount"] == 3 && (long)((Dictionary<string, object>)rows[1])["balanceAfter"] == 55 && (long)oldest["balanceAfter"] == 65 && (long)oldest["amount"] == 15,
            newest["balanceAfter"] + "/" + oldest["balanceAfter"]);
        cache.Invalidate(steamId);
        var stale = cache.Get(steamId);
        Check("slot-invalidate-refetches-keeping-values", (string)stale["state"] == "loading" && (long)stale["balance"] == 58 && queued.Count == 1, (string)stale["state"]);
        now += WalletCache.FreshMs;
        Check("slot-bad-steam", (string)cache.Get("abc")["state"] == "unavailable", null);
    }

    // ---- live, against the Controller --------------------------------------

    private const string Player = "76561198000000042";
    private const long Identity = 144115188075855900L;

    private static string _controller;
    private static string _operator;
    private static int _session = 0x500;

    private static Dictionary<string, object> Operator(string method, string path, string body)
    {
        var response = new HttpBridgeTransport().Send(method, _controller + path, "Bearer " + _operator, body, 15000);
        var json = string.IsNullOrEmpty(response.Body) ? null : BridgeClient.Serializer().DeserializeObject(response.Body) as Dictionary<string, object>;
        if (response.Status != 200)
        {
            throw new InvalidOperationException(method + " " + path + " -> " + response.Status + " " + response.Body);
        }

        return json;
    }

    private static void Games(BridgeCredential credential)
    {
        var client = new BridgeClient(credential, new HttpBridgeTransport(), null, 3, 100, 15000);
        var games = new ArcadeGames(client, null);
        var list = games.Games();
        Check("games-listed-closed", list.Ok && list.Text.Contains("Blackjack (Casino, 1 player): closed") && list.Text.Contains("Klang Chess (Board, 1-2 players): closed"), list.Text);
        var refused = games.BlackjackDeal(Player, 5, Hex(900));
        Check("games-closed-refused", !refused.Ok && refused.Text == "That game is not open yet.", refused.Text);
        foreach (var game in new[] { "blackjack", "chess", "snake" })
        {
            Operator("PUT", "/v1/arcade/games/" + game, "{\"approved\":true,\"by\":\"l8-test\"}");
        }

        list = games.Games();
        Check("games-listed-open", list.Ok && list.Text.Contains("Blackjack (Casino, 1 player): open") && list.Text.Contains("Snake (Arcade, 1 player): open"), list.Text);

        // The panel's wallet snapshot carries the games list.
        var cache = new WalletCache { Background = delegate(Action work) { work(); } };
        cache.Fetch = delegate(string steam)
        {
            var wallet = client.Get("/v1/arcade/node/players/" + steam);
            return new KeyValuePair<Dictionary<string, object>, System.Collections.IList>(wallet.Json["wallet"] as Dictionary<string, object>, new List<object>());
        };
        cache.Games = new GamesList { Fetch = delegate { return BankingLane.Items(client.Get("/v1/arcade/node/games").Json, "games"); } };
        var snapshot = cache.Get(Player);
        var rows = snapshot.ContainsKey("games") ? snapshot["games"] as System.Collections.IList : null;
        var first = rows != null && rows.Count == 13 ? rows[0] as Dictionary<string, object> : null;
        Check("wallet-snapshot-games", first != null && (string)first["id"] == "blackjack" && (string)first["title"] == "Blackjack" && (string)first["category"] == "Casino"
            && (string)first["players"] == "1" && (string)first["play"] == "!arcade blackjack <stake>" && (string)first["state"] == "open" && first.Count == 6, rows == null ? "none" : rows.Count.ToString(CultureInfo.InvariantCulture));

        Check("wallet-snapshot-no-prizes-field-without-reply", !snapshot.ContainsKey("prizesThisWeek"), "present");
        // A3 (L7's Games page): the prize switch rides along from the same games fetch.
        var withPrizes = new WalletCache { Background = delegate(Action work) { work(); }, Fetch = cache.Fetch };
        withPrizes.Games = new GamesList { FetchReply = delegate { return client.Get("/v1/arcade/node/games").Json; } };
        var prizeSnapshot = withPrizes.Get(Player);
        Check("wallet-snapshot-prizes-this-week", prizeSnapshot.ContainsKey("prizesThisWeek") && (bool)prizeSnapshot["prizesThisWeek"] == false
            && ((System.Collections.IList)prizeSnapshot["games"]).Count == 13, prizeSnapshot.ContainsKey("prizesThisWeek") ? prizeSnapshot["prizesThisWeek"].ToString() : "absent");
        // Blackjack: a hand to its end, the seed revealed against the commit.
        var hand = games.BlackjackDeal(Player, 5, Hex(901));
        var steps = 0;
        while (hand.Ok && hand.Json["settled"] == null && steps++ < 10)
        {
            hand = games.BlackjackAct(Player, "stand", Hex(910 + steps));
        }

        var settled = hand.Ok ? hand.Json["settled"] as Dictionary<string, object> : null;
        var seedText = settled == null ? null : settled["seed"] as string;
        var commitOk = false;
        if (seedText != null)
        {
            var seed = new byte[32];
            for (var i = 0; i < 32; i++)
            {
                seed[i] = Convert.ToByte(seedText.Substring(i * 2, 2), 16);
            }

            using (var sha = System.Security.Cryptography.SHA256.Create())
            {
                commitOk = BitConverter.ToString(sha.ComputeHash(seed)).Replace("-", string.Empty).ToLowerInvariant() == (string)hand.Json["commit"];
            }
        }

        Check("blackjack-hand-settles-and-reveals", settled != null && commitOk && hand.Text.Contains("Blackjack (stake 5)") && hand.Text.Contains("Back to you:"), hand.Text);
        var replay = games.BlackjackDeal(Player, 5, Hex(901));
        Check("blackjack-deal-replays", replay.Ok && (string)replay.Json["round"] == (string)hand.Json["round"], replay.Ok ? (string)replay.Json["round"] : replay.Text);

        // A4: Klang Roulette, Ore Reels and Hi-Lo, closed until the owner opens them.
        var closedSpin = games.RouletteSpin(Player, new List<KeyValuePair<string, long>> { new KeyValuePair<string, long>("red", 2) }, Hex(5900));
        Check("roulette-closed", !closedSpin.Ok && closedSpin.Text == "That game is not open yet.", closedSpin.Text);
        foreach (var game in new[] { "roulette", "ore_reels", "hilo" })
        {
            Operator("PUT", "/v1/arcade/games/" + game, "{\"approved\":true,\"by\":\"l8-test\"}");
        }

        var spin = games.RouletteSpin(Player, new List<KeyValuePair<string, long>> { new KeyValuePair<string, long>("red", 2), new KeyValuePair<string, long>("17", 1) }, Hex(5901));
        Check("roulette-spin", spin.Ok && spin.Text.StartsWith("Klang Roulette: the ball lands on ", StringComparison.Ordinal) && spin.Text.Contains("Your bets: red 2; 17 1;")
            && spin.Text.Contains(" of 3 tokens.") && spin.Text.Contains("seed "), spin.Text);
        var badBet = games.RouletteSpin(Player, new List<KeyValuePair<string, long>> { new KeyValuePair<string, long>("green", 2) }, Hex(5902));
        Check("roulette-bad-bet-worded", !badBet.Ok && badBet.Text.StartsWith("Bets: a number 0-36", StringComparison.Ordinal), badBet.Text);
        var reels = games.ReelsSpin(Player, 2, Hex(5903));
        Check("reels-spin", reels.Ok && reels.Text.StartsWith("Ore Reels: ", StringComparison.Ordinal) && reels.Text.Split('|').Length == 3, reels.Text);
        var hilo = games.HiLoDeal(Player, 2, Hex(5904));
        Check("hilo-deal", hilo.Ok && hilo.Text.StartsWith("Hi-Lo (stake 2): ", StringComparison.Ordinal) && hilo.Text.Contains("!arcade hilo higher, lower or cash"), hilo.Text);
        var busy = games.HiLoDeal(Player, 2, Hex(5905));
        Check("hilo-one-hand-at-a-time", !busy.Ok && busy.Text.StartsWith("Finish your Hi-Lo hand first", StringComparison.Ordinal), busy.Text);
        // L9-14 #5: no cash-out before the first call.
        var cashed = games.HiLoAct(Player, "cash", Hex(5906));
        Check("hilo-no-cash-before-a-call", !cashed.Ok && cashed.Text == "Make a call first: !arcade hilo higher or lower.", cashed.Text);
        var shown = games.HiLoShow(Player);
        Check("hilo-show", shown.Ok && shown.Text.Contains("!arcade hilo higher, lower or cash"), shown.Text);
        // A4 part 2: 10,000 dice, solo for an entry fee.
        Operator("PUT", "/v1/arcade/games/dice", "{\"approved\":true,\"by\":\"l8-test\"}");
        var dice = games.DiceStart(Player, 2, Hex(5910));
        Check("dice-start", dice.Ok && dice.Text.StartsWith("10,000 dice (entry 2): turn ", StringComparison.Ordinal) && dice.Text.Contains("Set aside:")
            && dice.Text.Contains("!arcade dice roll <dice>"), dice.Text);
        var noScore = games.DiceAct(Player, "roll:", Hex(5911));
        Check("dice-roll-needs-dice", !noScore.Ok, noScore.Text);
        // Bank the best set-aside on offer.
        var best = dice.Ok ? ((System.Collections.IList)((Dictionary<string, object>)dice.Json["dice"])["choices"])[0] as Dictionary<string, object> : null;
        var faces = new StringBuilder();
        if (best != null)
        {
            foreach (var die in (System.Collections.IList)best["dice"])
            {
                faces.Append(Convert.ToString(die, CultureInfo.InvariantCulture));
            }
        }

        var banked = games.DiceAct(Player, "bank:" + faces, Hex(5912));
        Check("dice-bank", banked.Ok && banked.Text.Contains("turn 2, banked ") && !banked.Text.Contains("banked 0,"), banked.Text);
        var diceBusy = games.DiceStart(Player, 2, Hex(5913));
        Check("dice-one-game-at-a-time", !diceBusy.Ok && diceBusy.Text.StartsWith("Finish your game of 10,000 first", StringComparison.Ordinal), diceBusy.Text);
        var diceShown = games.DiceShow(Player);
        Check("dice-show", diceShown.Ok && diceShown.Text.StartsWith("10,000 dice (entry 2)", StringComparison.Ordinal), diceShown.Text);
        // A4 part 3: Texas hold'em, two players at one table.
        const string Rival = "76561198000000077";
        Operator("PUT", "/v1/arcade/games/holdem", "{\"approved\":true,\"by\":\"l8-test\"}");
        Operator("POST", "/v1/arcade/players/" + Rival + "/adjust",
            "{\"requestId\":\"" + BankingLane.NewRequestId() + "\",\"bucket\":\"bonus\",\"delta\":60,\"reason\":\"test stake\",\"by\":\"l8-test\"}");
        Operator("POST", "/v1/arcade/players/" + Player + "/adjust",
            "{\"requestId\":\"" + BankingLane.NewRequestId() + "\",\"bucket\":\"bonus\",\"delta\":60,\"reason\":\"test stake\",\"by\":\"l8-test\"}");
        var noTables = games.HoldemTables();
        Check("holdem-no-tables", noTables.Ok && noTables.Text.StartsWith("No hold'em tables are open.", StringComparison.Ordinal), noTables.Text);
        var tableOpened = games.HoldemOpen(Player, 1, 40, 6, Hex(5920));
        Check("holdem-open", tableOpened.Ok && tableOpened.Text.StartsWith("Hold'em ht-", StringComparison.Ordinal) && tableOpened.Text.Contains("waiting for players"), tableOpened.Text);
        var tableId = tableOpened.Ok ? (string)((Dictionary<string, object>)tableOpened.Json["view"])["table"] : "ht-none";
        var listed = games.HoldemTables();
        Check("holdem-tables", listed.Ok && listed.Text.Contains(tableId + ": blinds 1/2, 1 of 6 seats"), listed.Text);
        var seatedTwice = games.HoldemOpen(Player, 1, 40, 6, Hex(5921));
        Check("holdem-one-table-each", !seatedTwice.Ok && seatedTwice.Text.StartsWith("You are already at a hold'em table", StringComparison.Ordinal), seatedTwice.Text);
        var rivalJoined = games.HoldemJoin(Rival, tableId, 40, Hex(5922));
        Check("holdem-join-starts-a-hand", rivalJoined.Ok && rivalJoined.Text.Contains("hand 1 preflop") && rivalJoined.Text.Contains("| your cards "), rivalJoined.Text);
        // Whoever is to act folds; the other wins the blinds.
        var mineView = games.HoldemShow(Player);
        var toAct = mineView.Text.Contains(Player + " 39 [button] <- to act") || mineView.Text.Contains("Your move:") ? Player : Rival;
        var folded = games.HoldemAct(toAct, "fold", Hex(5923));
        Check("holdem-fold-ends-the-hand", folded.Ok && folded.Text.Contains("Last hand 1:") && folded.Text.Contains(" won "), folded.Text);
        var notTurn = games.HoldemAct(toAct == Player ? Rival : Player, "raise:2", Hex(5924));
        Check("holdem-raise-worded", !notTurn.Ok, notTurn.Text);
        // L9-17 C: the other player last saw hand 1, so a move now (hand 2) is for a decision gone by.
        Check("holdem-stale-move-refused", !notTurn.Ok && notTurn.Text == "The hand has moved on. Look again: !arcade holdem.", notTurn.Text);
        var leftRival = games.HoldemLeave(Rival, Hex(5925));
        var leftMe = games.HoldemLeave(Player, Hex(5926));
        // A4: a 10,000 dice pot table; leaving before it fills refunds the entry.
        Operator("PUT", "/v1/arcade/games/dice_table", "{\"approved\":true,\"by\":\"l8-test\"}");
        const string Roller = "76561198000000078";
        Operator("POST", "/v1/arcade/players/" + Roller + "/adjust",
            "{\"requestId\":\"" + BankingLane.NewRequestId() + "\",\"bucket\":\"bonus\",\"delta\":20,\"reason\":\"test stake\",\"by\":\"l8-test\"}");
        var potOpen = games.DiceTableOpen(Roller, 5, 3, Hex(5930));
        Check("dicetable-open", potOpen.Ok && potOpen.Text.Contains("waiting for 3 players (1 seated)"), potOpen.Text);
        var potList = games.DiceTables();
        Check("dicetable-tables", potList.Ok && potList.Text.Contains(": entry 5, 1 of 3 seats"), potList.Text);
        var notStarted = games.DiceTableAct(Roller, "bank:", Hex(5931));
        Check("dicetable-not-started", !notStarted.Ok && notStarted.Text == "The game starts when every seat is taken.", notStarted.Text);
        var potLeft = games.DiceTableLeave(Roller, Hex(5932));
        Check("dicetable-leave-refunds", potLeft.Ok && potLeft.Text.Contains("your entry of 5 tokens is back"), potLeft.Text);
        // A4: Klang Roulette's shared wheel (roulette is open already): one bettor, ready, spun.
        var wheelOpen = games.WheelSimple(Roller, "open", Hex(5940));
        Check("wheel-open", wheelOpen.Ok && wheelOpen.Text.Contains("place bets to open the betting window"), wheelOpen.Text);
        var wheelBet = games.WheelBet(Roller, new List<KeyValuePair<string, long>> { new KeyValuePair<string, long>("red", 2) }, Hex(5941));
        Check("wheel-bet-opens-window", wheelBet.Ok && wheelBet.Text.Contains("betting open, 1 bet so far"), wheelBet.Text);
        var wheelTwice = games.WheelBet(Roller, new List<KeyValuePair<string, long>> { new KeyValuePair<string, long>("red", 2) }, Hex(5942));
        Check("wheel-one-bet-a-spin", !wheelTwice.Ok && wheelTwice.Text.StartsWith("Your bets for this spin are down.", StringComparison.Ordinal), wheelTwice.Text);
        var wheelSpun = games.WheelSimple(Roller, "ready", Hex(5943));
        Check("wheel-spins-when-all-ready", wheelSpun.Ok && wheelSpun.Text.Contains("Last spin 1: ") && wheelSpun.Text.Contains(" of 2;"), wheelSpun.Text);
        var wheelLeft = games.WheelSimple(Roller, "leave", Hex(5944));
        Check("wheel-leave", wheelLeft.Ok, wheelLeft.Text);
        Check("holdem-leave",leftRival.Ok && leftMe.Ok && (leftRival.Text.Contains("tokens back") || leftRival.Text.Contains("when this hand ends")) && leftMe.Text.Length > 0, leftRival.Text + " / " + leftMe.Text);

        // Chess against the computer: White (the AI) has moved when the answer comes.
        var chess = games.ChessAi(Player, "medium", "black", Hex(920));
        var room = chess.Ok ? chess.Json["room"] as Dictionary<string, object> : null;
        Check("chess-ai-moves-first", room != null && ((System.Collections.IList)room["moves"]).Count == 1 && chess.Text.Contains("Your move"), chess.Text);
        var moved = games.ChessMove(Player, null, "e7e5", Hex(921));
        room = moved.Ok ? moved.Json["room"] as Dictionary<string, object> : null;
        Check("chess-move-and-reply", room != null && ((System.Collections.IList)room["moves"]).Count == 3, moved.Text);
        var illegal = games.ChessMove(Player, null, "e5e3", Hex(922));
        Check("chess-illegal-refused", !illegal.Ok && illegal.Text == "That move is not legal here.", illegal.Text);
        var mine = games.ChessList(Player);
        Check("chess-list", mine.Ok && mine.Text.Contains("rating 1200"), mine.Text);

        // Snake: the client records, the node replays and reports its own score.
        var run = games.SnakeStart(Player, Hex(930));
        var runId = run.Ok ? (string)run.Json["run"] : null;
        var recorder = new SnakeRecorder(run.Ok ? (string)run.Json["seed"] : new string('0', 64));
        while (!recorder.Sim.Ended)
        {
            recorder.Tick();
        }

        var log = recorder.Finish();
        // Real time must cover the run (the node allows 66 ticks/s plus 60).
        Thread.Sleep(Math.Max(0, (recorder.Sim.EndTick - 60) * 1000 / 66 + 200));
        var finished = games.SnakeFinish(Player, runId, log, Hex(931));
        Check("snake-run-verified", finished.Ok && (string)finished.Json["state"] == "verified" && ArcadeText.Number(finished.Json, "score") == recorder.Sim.Score, finished.Text);
        // A retry (an answer lost on the way) gets the same verdict; the run still counts once.
        var twice = games.SnakeFinish(Player, runId, "0;", Hex(932));
        Check("snake-finish-retry-same-verdict", twice.Ok && twice.Text == finished.Text, twice.Text);
        var stranger = games.SnakeFinish("76561198000000999", runId, log, Hex(935));
        Check("snake-run-is-the-players", !stranger.Ok, stranger.Text);
        var forgedRun = games.SnakeStart(Player, Hex(933));
        // Long enough for its 150 ticks, so the refusal is the forged input itself.
        Thread.Sleep(1700);
        var forged = games.SnakeFinish(Player, (string)forgedRun.Json["run"], "150;0L", Hex(934));
        Check("snake-forged-log-not-counted", forged.Ok && (string)forged.Json["state"] == "refused" && (string)forged.Json["reason"] == "illegal-input", forged.Text);

        // A3: a Tower Drop run (played to a quick miss), the puzzles over chat, the boards.
        foreach (var game in new[] { "tower_drop", "uranium_rush", "hanoi", "mines" })
        {
            Operator("PUT", "/v1/arcade/games/" + game, "{\"approved\":true,\"by\":\"l8-test\"}");
        }

        Operator("PUT", "/v1/arcade/settings/hanoi_disks", "{\"value\":3,\"by\":\"l8-test\"}");
        // L9-12 A8: prizes ship off; the owner sets a table.
        Operator("PUT", "/v1/arcade/settings/weekly_prizes", "{\"value\":[{\"board\":\"hanoi\",\"place\":1,\"tokens\":50},{\"board\":\"hanoi\",\"place\":2,\"tokens\":30},{\"board\":\"hanoi\",\"place\":3,\"tokens\":20}],\"by\":\"l8-test\"}");
        var tower = games.RunStart(Player, "tower_drop", Hex(940));
        Check("tower-run-started", tower.Ok && ((string)tower.Json["run"]).StartsWith("td-", StringComparison.Ordinal) && tower.Text.StartsWith("Tower Drop run", StringComparison.Ordinal), tower.Text);
        var stack = TowerMiss(tower.Ok ? (string)tower.Json["seed"] : new string('0', 64));
        // Real time must cover the run (66 ticks/s plus 60).
        Thread.Sleep(Math.Max(0, (stack.Sim.EndTick - 60) * 1000 / 66 + 200));
        var towerDone = games.RunFinish(Player, (string)tower.Json["run"], stack.Finish(), Hex(941));
        Check("tower-run-verified", towerDone.Ok && (string)towerDone.Json["state"] == "verified" && ArcadeText.Number(towerDone.Json, "score") == 10
            && towerDone.Text == "Tower Drop: 10 points (best 10).", towerDone.Text);
        var noGame = games.RunStart(Player, "chess", Hex(942));
        Check("run-start-only-replayed-games", !noGame.Ok && noGame.Code == "no-game", noGame.Code);
        var hanoiClock = System.Diagnostics.Stopwatch.StartNew();
        var hanoi = games.Hanoi(Player, "new", 0, 0, Hex(950));
        Check("hanoi-new", hanoi.Ok && hanoi.Text.Contains("Tower of Hanoi (3 disks)") && hanoi.Text.Contains("Peg 1: 3 2 1"), hanoi.Text);
        var wrong = games.Hanoi(Player, "move", 2, 3, Hex(951));
        Check("hanoi-empty-peg-refused", !wrong.Ok && wrong.Text == "That peg is empty.", wrong.Text);
        var pegs = new[] { 1, 3, 1, 2, 3, 2, 1, 3, 2, 1, 2, 3, 1, 3 };
        GameReply step = null;
        for (var i = 0; i < pegs.Length; i += 2)
        {
            step = games.Hanoi(Player, "move", pegs[i], pegs[i + 1], Hex(952 + i));
        }

        // Seven quick moves: solved, but flagged as faster than a person (L9-12 A5: under 400 ms a move,
        // 2.8 s in all). On a loaded machine the round trips alone can pass 2.8 s; then the solve is
        // rightly not flagged, and it counts on the board.
        var hanoiSlow = hanoiClock.ElapsedMilliseconds >= 2800;
        var hanoiFlagged = step != null && step.Text.Contains("faster than a person can");
        Check("hanoi-solved-and-flagged", step != null && step.Ok && step.Text.Contains("Solved! Score 300") && (hanoiFlagged || hanoiSlow), (step == null ? "none" : step.Text) + " (" + hanoiClock.ElapsedMilliseconds + " ms)");
        var mines = games.Mines(Player, "new", "easy", null, Hex(970));
        Check("mines-new", mines.Ok && mines.Text.StartsWith("Mine Sweep (easy, 10 mines", StringComparison.Ordinal) && mines.Json["seed"] == null, mines.Text);
        var opened = games.Mines(Player, "open", null, "E5", Hex(971));
        Check("mines-first-open-safe", opened.Ok && (string)opened.Json["state"] != "lost", opened.Text);
        var badCell = games.Mines(Player, "open", null, "Z99", Hex(972));
        Check("mines-bad-cell", !badCell.Ok && badCell.Text == "Name a cell on the board, for example E5.", badCell.Text);
        var off = games.Games();
        Check("games-prizes-off-by-default", off.Ok && off.Text.EndsWith("\nPrizes this week: off", StringComparison.Ordinal), off.Text);
        var boards = games.Boards(Player, null);
        Check("boards-text", boards.Ok && boards.Text.StartsWith("Weekly boards, week of ", StringComparison.Ordinal) && boards.Text.Contains("h left). Prizes this week: off:") && boards.Text.Contains("Tower Drop: 1. " + Player + " 10;")
            // A3c: the prize switch is off here, so no board shows its amounts.
            && boards.Text.Contains(hanoiFlagged ? "Tower of Hanoi: no scores yet No prizes on this board this week." : "Tower of Hanoi: 1. " + Player + " 300; You: 1 (300). No prizes on this board this week.") && !boards.Text.Contains("free tokens."), boards.Text);
        var oneBoard = games.Boards(Player, "hanoi");
        Check("boards-one", oneBoard.Ok && oneBoard.Text.Contains("Tower of Hanoi:") && !oneBoard.Text.Contains("Snake:"), oneBoard.Text);
        var slotRun = games.Invoke(Player, "run.start", new Dictionary<string, object> { { "game", "tower_drop" }, { "requestId", Hex(980) } });
        Check("slot-run-start", (bool)slotRun["ok"] && ((string)((Dictionary<string, object>)slotRun["data"])["run"]).StartsWith("td-", StringComparison.Ordinal), (string)slotRun["text"]);
        var slotStack = TowerMiss((string)((Dictionary<string, object>)slotRun["data"])["seed"]);
        var slotLog = slotStack.Finish();
        Thread.Sleep(Math.Max(0, (slotStack.Sim.EndTick - 60) * 1000 / 66 + 200));
        var slotFinish = games.Invoke(Player, "run.finish", new Dictionary<string, object> { { "run", ((Dictionary<string, object>)slotRun["data"])["run"] }, { "log", slotLog }, { "requestId", Hex(981) } });
        Check("slot-run-finish", (bool)slotFinish["ok"] && (string)((Dictionary<string, object>)slotFinish["data"])["state"] == "verified", (string)slotFinish["text"]);
        var slotBoards = games.Invoke(Player, "boards", new Dictionary<string, object> { { "board", "tower_drop" } });
        Check("slot-boards", (bool)slotBoards["ok"] && ((string)slotBoards["text"]).Contains("Tower Drop:"), (string)slotBoards["text"]);

        // The panel's slot.
        var answer = games.Invoke(Player, "games", null);
        Check("games-slot", (bool)answer["ok"] && ((string)answer["text"]).StartsWith("Arcade games here:", StringComparison.Ordinal), (string)answer["text"]);
        var bad = games.Invoke("not-a-steam-id", "games", null);
        Check("games-slot-refuses-bad-steam", !(bool)bad["ok"], (string)bad["code"]);
        // Ops with a chat form go through Commands (ranks, cooldowns, audit), never the slot.
        var skip = games.Invoke(Player, "blackjack.deal", new Dictionary<string, object> { { "stake", 5 } });
        Check("games-slot-only-snake-and-list", !(bool)skip["ok"] && (string)skip["code"] == "unknown-op", (string)skip["code"]);
        var limits = games.SetLossLimit(Player, 50);
        Check("limits-set", limits.Ok && limits.Text.Contains("daily loss limit 50 tokens"), limits.Text);
    }

    /// <summary>Tower Drop: land row 0 at column 0, then drop row 1 from column 4 (a miss), 10 points.</summary>
    private static TowerDropRecorder TowerMiss(string seed)
    {
        var tower = new TowerDropRecorder(seed);
        while (!(tower.Sim.X == 0 && !tower.Sim.MovesNextTick))
        {
            tower.Tick();
        }

        tower.Drop();
        tower.Tick();
        while (tower.Sim.X != 4)
        {
            tower.Tick();
        }

        tower.Drop();
        while (!tower.Sim.Ended)
        {
            tower.Tick();
        }

        return tower;
    }

    /// <summary>A3: a fake Controller that issues a Uranium Rush run and keeps the finish body.</summary>
    private sealed class FlagTransport : IBridgeTransport
    {
        public string FinishBody;

        public BridgeResponse Send(string method, string url, string authorization, string body, int timeoutMilliseconds)
        {
            if (url.Contains("/finish"))
            {
                FinishBody = body;
                return new BridgeResponse { Status = 200, Body = "{\"state\":\"verified\",\"score\":0,\"best\":0,\"flags\":[\"perfect-play\"],\"counted\":false}" };
            }

            return new BridgeResponse
            {
                Status = 200,
                Body = "{\"run\":\"ur-" + new string('b', 24) + "\",\"seed\":\"" + new string('5', 64) + "\",\"rulesVersion\":\"uranium-rush/1\",\"maxTicks\":3600}"
            };
        }
    }

    /// <summary>A3: the node replays the run and sends its own bot flags; an ordinary run sends none.</summary>
    private static void RunFlagsUnit()
    {
        string reason;
        var credential = BridgeCredential.Parse("{\"schema\":\"heimdall.bridge-credential.v1\",\"controller\":\"http://127.0.0.1:9\",\"cluster\":\"" + new string('1', 32) +
            "\",\"node\":\"alpha\",\"world\":\"" + new string('2', 32) + "\",\"session\":\"" + new string('3', 32) + "\",\"sequence\":\"1\",\"credential\":\"" + new string('4', 64) + "\"}", out reason);
        long clock = 1000000;
        foreach (var bot in new[] { true, false })
        {
            var transport = new FlagTransport();
            var games = new ArcadeGames(new BridgeClient(credential, transport, null, 1, 1, 1000), delegate { return clock; });
            var start = games.RunStart("76561198000000001", "uranium_rush", Hex(bot ? 3000 : 3001));
            var recorder = new UraniumRushRecorder((string)start.Json["seed"]);
            while (!recorder.Sim.Ended)
            {
                recorder.SetVelocity(bot ? UraniumRushVerifier.ChaseSpeed(recorder.Sim) : (recorder.Sim.TickCount / 120 % 2 == 0 ? 6 : -6));
                recorder.Tick();
            }

            clock += 70000;
            var finished = games.RunFinish("76561198000000001", (string)start.Json["run"], recorder.Finish(), Hex(bot ? 3002 : 3003));
            var sent = transport.FinishBody ?? string.Empty;
            if (bot)
            {
                Check("run-flags-sent-by-node", sent.Contains("\"flags\":[\"perfect-play\"]") && sent.Contains("\"verified\":true"), sent);
                Check("run-flagged-text", finished.Text.Contains("flagged (perfect-play)") && finished.Text.Contains("once the owner has looked at it"), finished.Text);
            }
            else
            {
                Check("run-no-flags-for-ordinary-play", sent.Contains("\"flags\":[]") && sent.Contains("\"verified\":true"), sent);
            }
        }
    }

    /// <summary>L9-06 #2: a fake Controller that issues a fresh snake run per start.</summary>
    private sealed class SnakeStartTransport : IBridgeTransport
    {
        private int _next;

        public BridgeResponse Send(string method, string url, string authorization, string body, int timeoutMilliseconds)
        {
            _next++;
            if (url.Contains("/finish"))
            {
                return new BridgeResponse { Status = 200, Body = "{\"state\":\"refused\",\"reason\":\"bad-log\",\"score\":0}" };
            }

            var run = "sn-" + _next.ToString("x24", CultureInfo.InvariantCulture);
            return new BridgeResponse
            {
                Status = 200,
                Body = "{\"run\":\"" + run + "\",\"seed\":\"" + new string('a', 64) + "\",\"rulesVersion\":\"snake/1\",\"maxTicks\":72000}"
            };
        }
    }

    private static void SnakeRunsUnit()
    {
        string reason;
        var credential = BridgeCredential.Parse("{\"schema\":\"heimdall.bridge-credential.v1\",\"controller\":\"http://127.0.0.1:9\",\"cluster\":\"" + new string('1', 32) +
            "\",\"node\":\"alpha\",\"world\":\"" + new string('2', 32) + "\",\"session\":\"" + new string('3', 32) + "\",\"sequence\":\"1\",\"credential\":\"" + new string('4', 64) + "\"}", out reason);
        if (credential == null)
        {
            Check("snake-runs-unit-credential", false, reason);
            return;
        }

        var games = new ArcadeGames(new BridgeClient(credential, new SnakeStartTransport(), null, 1, 1, 1000), null);
        var a = games.SnakeStart("76561198000000001", Hex(1));
        for (var i = 0; i < 600; i++)
        {
            games.SnakeStart("76561198000000002", Hex(100 + i));
        }

        // A's run survives B's 600 starts; the node holds A's and B's latest, not 601.
        var held = games.RunsHeld;
        var finish = games.SnakeFinish("76561198000000001", (string)a.Json["run"], "1;", Hex(2));
        Check("snake-a-run-survives-b-starting-600", finish.Code != "no-run" && held == 2, finish.Code + " held=" + held);
        // A new start ends the player's previous run on the node.
        var first = games.SnakeStart("76561198000000003", Hex(900));
        games.SnakeStart("76561198000000003", Hex(901));
        var old = games.SnakeFinish("76561198000000003", (string)first.Json["run"], "1;", Hex(902));
        Check("snake-new-start-ends-old-run", old.Code == "no-run", old.Code);
        // Full: the oldest run goes, never all of them.
        var many = new ArcadeGames(new BridgeClient(credential, new SnakeStartTransport(), null, 1, 1, 1000), null);
        for (var i = 0; i < ArcadeGames.MaxRuns + 10; i++)
        {
            many.SnakeStart((76561198000100000L + i).ToString(CultureInfo.InvariantCulture), Hex(2000 + i));
        }

        Check("snake-full-map-evicts-oldest", many.RunsHeld == ArcadeGames.MaxRuns, many.RunsHeld.ToString(CultureInfo.InvariantCulture));
    }

    private static string Hex(int n)
    {
        return n.ToString("x32", CultureInfo.InvariantCulture);
    }

    private static BridgeCredential Enroll(string node)
    {
        _session++;
        var session = _session.ToString("x32", CultureInfo.InvariantCulture);
        var enrolled = Operator("POST", "/v1/nodes/enroll",
            "{\"node\":\"" + node + "\",\"world\":\"" + 6.ToString("x32", CultureInfo.InvariantCulture) + "\",\"session\":\"" + session + "\"}");
        var file = "{\"schema\":\"heimdall.bridge-credential.v1\",\"controller\":\"" + _controller + "\",\"cluster\":\"" + enrolled["cluster"] +
                   "\",\"node\":\"" + node + "\",\"world\":\"" + enrolled["world"] + "\",\"session\":\"" + enrolled["session"] +
                   "\",\"sequence\":\"" + enrolled["sequence"] + "\",\"credential\":\"" + enrolled["credential"] + "\"}";
        string reason;
        var credential = BridgeCredential.Parse(file, out reason);
        if (credential == null)
        {
            throw new InvalidOperationException("credential: " + reason);
        }

        return credential;
    }

    /// <summary>One boot of a node: a lane plus a "game thread" ticking the world.</summary>
    private sealed class Boot : IDisposable
    {
        public readonly BankingLane Lane;
        private readonly World _world;
        private readonly Thread _game;
        private volatile bool _stop;
        public long SavedOnDisk = -1;

        public Boot(BridgeCredential credential, World world)
        {
            _world = world;
            Lane = new BankingLane(new BridgeClient(credential, new HttpBridgeTransport(), null, 3, 100, 15000), null);
            Lane.SavedSeqProbe = delegate { return SavedOnDisk; };
            Lane.Start();
            _game = new Thread(delegate()
            {
                while (!_stop)
                {
                    Lane.GameTick(_world.Bank, _world.Seq);
                    Thread.Sleep(5);
                }
            }) { IsBackground = true };
            _game.Start();
            Lane.Reconcile(world.Seq.Read());
        }

        public bool WaitOpen()
        {
            var until = DateTime.UtcNow.AddSeconds(20);
            while (DateTime.UtcNow < until)
            {
                if (Lane.State == "open")
                {
                    return true;
                }

                if (Lane.State.StartsWith("closed:", StringComparison.Ordinal))
                {
                    return false;
                }

                Thread.Sleep(20);
            }

            return false;
        }

        public string Order(string kind, long tokens, out bool ok)
        {
            var done = new ManualResetEvent(false);
            var text = string.Empty;
            var success = false;
            Lane.Order(BankingLane.NewRequestId(), Player, Identity, kind, tokens, delegate(bool good, string reply)
            {
                success = good;
                text = reply;
                done.Set();
            });
            done.WaitOne(30000);
            ok = success;
            return text;
        }

        public void Dispose()
        {
            _stop = true;
            Lane.Dispose();
            _game.Join(2000);
        }
    }

    private static Dictionary<string, object> Wallet()
    {
        return Operator("GET", "/v1/arcade/players/" + Player, null)["wallet"] as Dictionary<string, object>;
    }

    private static long W(string key)
    {
        return ArcadeText.Number(Wallet(), key);
    }

    private static void Live(string controller, string operatorToken)
    {
        _controller = controller.TrimEnd('/');
        _operator = operatorToken;
        Operator("PUT", "/v1/arcade/settings/enabled", "{\"value\":true,\"by\":\"l8-test\"}");
        Operator("PUT", "/v1/arcade/settings/home_nodes", "{\"value\":[\"alpha\"],\"by\":\"l8-test\"}");
        Operator("POST", "/v1/arcade/no-real-money", "{\"confirm\":true,\"by\":\"l8-test\"}");
        Operator("PUT", "/v1/arcade/settings/buying_enabled", "{\"value\":true,\"by\":\"l8-test\"}");
        Operator("POST", "/v1/arcade/players/" + Player + "/adjust",
            "{\"requestId\":\"" + BankingLane.NewRequestId() + "\",\"bucket\":\"cashable\",\"delta\":50,\"reason\":\"test stake\",\"by\":\"l8-test\"}");

        var save = new World();
        save.Bank.Credits[Identity] = 100000;
        var world = save.Copy();

        // Boot 1: buy 5, then crash before any save.
        var boot = new Boot(Enroll("alpha"), world);
        Check("boot1-open", boot.WaitOpen(), boot.Lane.State);
        bool ok;
        var text = boot.Order("buy", 5, out ok);
        Check("buy-applied", ok && world.Bank.Credits[Identity] == 95000 && world.Seq.Seq == 1 && W("arriving") == 5, text);
        boot.Dispose();

        // Crash: the world reloads the save (no buy in it). Boot 2 voids the buy.
        world = save.Copy();
        boot = new Boot(Enroll("alpha"), world);
        Check("boot2-open", boot.WaitOpen(), boot.Lane.State);
        Check("crashed-buy-voided", W("arriving") == 0 && W("cashable") == 50 && world.Bank.Credits[Identity] == 100000, "arriving=" + W("arriving"));
        var notices = Wallet()["notices"] as System.Collections.IList;
        Check("void-notice", notices != null && notices.Count == 1, null);

        // Cash out 10 (8,000 SC), crash before the save: boot 3 pays again once.
        text = boot.Order("sell", 10, out ok);
        Check("sell-paid", ok && world.Bank.Credits[Identity] == 108000 && W("held") == 10, text);
        boot.Dispose();
        world = save.Copy();
        boot = new Boot(Enroll("alpha"), world);
        Check("boot3-open", boot.WaitOpen(), boot.Lane.State);
        Check("crashed-sell-repaid-once", world.Bank.Credits[Identity] == 108000 && W("held") == 10 && world.Seq.Seq == 2,
            "credits=" + world.Bank.Credits[Identity] + " seq=" + world.Seq.Seq);

        // A save on disk holds bank_seq 2: the cash-out settles.
        boot.SavedOnDisk = world.Seq.Seq;
        save = world.Copy();
        boot.Lane.CheckSaved(true);
        Check("save-settles", W("held") == 0 && W("cashable") == 40, "held=" + W("held"));

        // Buy 3, save (settled), then the operator restores the OLDER backup.
        var older = save.Copy();
        text = boot.Order("buy", 3, out ok);
        boot.SavedOnDisk = world.Seq.Seq;
        save = world.Copy();
        boot.Lane.CheckSaved(true);
        Check("buy-settled", ok && W("cashable") == 43 && W("arriving") == 0, text);
        boot.Dispose();
        world = older.Copy();
        boot = new Boot(Enroll("alpha"), world);
        Check("boot4-open", boot.WaitOpen(), boot.Lane.State);
        Check("restored-backup-recharges-settled-buy", world.Bank.Credits[Identity] == 108000 - 3000 && world.Seq.Seq == 3 && W("cashable") == 43,
            "credits=" + world.Bank.Credits[Identity] + " seq=" + world.Seq.Seq);
        boot.Dispose();

        // The lobby is not a home node.
        var lobbyWorld = new World();
        lobbyWorld.Bank.Credits[Identity] = 100000;
        var lobby = new Boot(Enroll("lobby"), lobbyWorld);
        Check("lobby-open", lobby.WaitOpen(), lobby.Lane.State);
        text = lobby.Order("buy", 1, out ok);
        Check("lobby-refuses-buy", !ok && text.Contains("home server") && lobbyWorld.Bank.Credits[Identity] == 100000, text);
        text = lobby.Order("sell", 1, out ok);
        Check("lobby-refuses-sell", !ok && text.Contains("home server"), text);
        lobby.Dispose();

        // ---- A2: the games, through the node's ArcadeGames against the real Controller.
        Games(Enroll("alpha"));

        var journal = Operator("GET", "/v1/arcade/journal?after=0&limit=1000", null)["journal"] as System.Collections.IList;
        Check("journal-export", journal != null && journal.Count > 0, journal == null ? "none" : journal.Count.ToString(CultureInfo.InvariantCulture));
    }
}

using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Security.Cryptography;
using System.Text;
using System.Threading;
using Heimdall.Native.Destination;
using Heimdall.Native.Shared.Engine;
using Heimdall.Sdk;
using Sandbox.Game.GameSystems.BankingAndCurrency;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using VRage.Plugins;

namespace Heimdall.Native.Arcade
{
    /// <summary>
    /// L8 A1: the arcade wallet on a node (<c>heimdall/docs/ARCADE-DESIGN.md</c> §2).
    ///
    /// Chat (and the L7 panel, through Commands' invoke slot, as <c>ext.arcade.*</c>):
    /// <list type="bullet">
    /// <item><c>!arcade tokens</c>: balances, debt, today's gift, notices.</item>
    /// <item><c>!arcade gift</c>: claim today's free tokens.</item>
    /// <item><c>!arcade buy N</c> / <c>!arcade sell N</c>: buy tokens with Space
    /// Credits or cash bought tokens out (home servers only).</item>
    /// <item><c>!arcade history</c>: the last receipts.</item>
    /// </list>
    ///
    /// The Controller holds the ledger; this plugin only moves credits, on the
    /// game thread, one order at a time, and writes each order's number into the
    /// world (ModAPI sandbox variable <c>heimdall.arcade.bank_seq</c>, saved in the
    /// checkpoint) in the same tick. After every boot banking stays closed until
    /// the Controller's reconcile is done. It never forces a save: bought tokens
    /// become usable once a save on disk holds the order.
    ///
    /// Banking is refused unless <c>Sandbox.Game.dll</c> matches the build the
    /// banking calls were checked on (L1's pin in SaveEvidence).
    ///
    /// Environment: <c>HEIMDALL_BRIDGE_FILE</c> (the node credential). Without it
    /// the plugin registers nothing.
    /// </summary>
    public sealed class ArcadePlugin : IPlugin
    {
        public const string PluginWord = "arcade";
        private const int ReadyFrames = 120;
        /// <summary>Gift posts, each already retried 3 times by the bridge client (A1.5: the 504 trap).</summary>
        private const int GiftAttempts = 5;

        private readonly List<IDisposable> _registrations = new List<IDisposable>();
        private BridgeClient _client;
        private BankingLane _lane;
        private string _bankingBlock;
        private long _frames;
        private long _readyAt = -1;
        private bool _reconcileStarted;
        private volatile bool _engineSaving = true;
        private volatile string _checkpointPath;
        private readonly KeenBank _bank = new KeenBank();
        private readonly WalletCache _wallets = new WalletCache();
        private Func<string, IDictionary<string, object>> _walletSlot;
        private ArcadeGames _games;
        private ArcadeGames _slotGames;
        private Func<string, string, IDictionary<string, object>, IDictionary<string, object>> _gamesSlot;
        private readonly SandboxSeq _seq = new SandboxSeq();
        private string _logPath;
        private readonly object _logGate = new object();
#if HEIMDALL_LAB
        private ArcadeLab _lab;
#endif

        public void Init(object gameInstance)
        {
            var bridge = Environment.GetEnvironmentVariable("HEIMDALL_BRIDGE_FILE");
            _logPath = Environment.GetEnvironmentVariable("HEIMDALL_ARCADE_LOG");
            if (string.IsNullOrEmpty(bridge))
            {
                Log("arcade-init", "bridge", "unset");
                return;
            }

            string reason;
            var credential = BridgeCredential.Load(bridge, out reason);
            if (credential == null)
            {
                Log("arcade-init", "bridge", "unavailable:" + reason);
                return;
            }

            _client = new BridgeClient(credential, new HttpBridgeTransport(), null, 3, 250, 15000);
            _bankingBlock = PinCheck();
            _lane = new BankingLane(new BridgeClient(credential, new HttpBridgeTransport(), null, 3, 250, 15000), Log);
            _lane.SavedSeqProbe = ProbeSaved;
            _lane.Start();
#if HEIMDALL_LAB
            _lab = ArcadeLab.Create(_lane, _bank, _seq, Log);
#endif
            // L7's panel reads balances and history from this slot; actions stay on ext.arcade.*.
            _wallets.Fetch = FetchWallet;
            _wallets.Banking = BankingWord;
            _walletSlot = _wallets.Get;
            AppDomain.CurrentDomain.SetData(WalletCache.Slot, _walletSlot);
            Register("tokens", "!arcade tokens", "Show your arcade tokens.", Tokens);
            Register("gift", "!arcade gift", "Claim today's free arcade tokens.", Gift);
            Register("buy", "!arcade buy <tokens>", "Buy arcade tokens with Space Credits (home servers).", delegate(CommandContext context) { Order(context, "buy"); });
            Register("sell", "!arcade sell <tokens>", "Cash bought arcade tokens out for Space Credits (home servers).", delegate(CommandContext context) { Order(context, "sell"); });
            Register("history", "!arcade history", "Show your last arcade receipts.", History);
            // A2: the first games. Each is closed until the owner approves it at the Controller.
            _games = new ArcadeGames(_client, null);
            _wallets.Games = new GamesList { FetchReply = FetchGamesReply };
            // The panel's slot: one attempt, 8 s at most (the panel drops answers after 20 s
            // and holds one request per player); it retries with the same requestId.
            _slotGames = new ArcadeGames(new BridgeClient(credential, new HttpBridgeTransport(), null, 1, 250, 8000), null);
            _gamesSlot = _slotGames.Invoke;
            AppDomain.CurrentDomain.SetData(ArcadeGames.Slot, _gamesSlot);
            Register("games", "!arcade games", "List the arcade games on this server.", delegate(CommandContext c) { Play(c, delegate { return _games.Games(); }); });
            Register("blackjack", "!arcade blackjack <stake>", "Deal a blackjack hand for a stake in tokens.", Blackjack);
            Register("hit", "!arcade hit", "Blackjack: take a card.", delegate(CommandContext c) { Play(c, delegate { return _games.BlackjackAct(Steam(c), "hit", c.RequestId); }); });
            Register("stand", "!arcade stand", "Blackjack: stand.", delegate(CommandContext c) { Play(c, delegate { return _games.BlackjackAct(Steam(c), "stand", c.RequestId); }); });
            // A4: the casino games played alone (closed until the owner approves them).
            Register("roulette", "!arcade roulette <bet> <tokens> [<bet> <tokens> ...]", "Klang Roulette: up to 8 bets on one spin (a number, red, black, odd, even, low, high, dozen1-3, column1-3).", Roulette);
            Register("reels", "!arcade reels <stake>", "Ore Reels: spin the three reels for a stake in tokens.", Reels);
            Register("hilo", "!arcade hilo [<stake> | higher | lower | cash]", "Hi-Lo: call whether the next card is higher or lower; cash out any time.", HiLo);
            Register("dice", "!arcade dice [<entry> | roll <dice> | bank [dice]]", "10,000 dice: reach 10,000 in as few turns as you can; fast games pay.", Dice);
            Register("wheel", "!arcade wheel [wheels | open | join <wheel> | bet <bet> <tokens> ... | spin | leave]", "Klang Roulette at a shared wheel: up to 8 players bet, one spin.", Wheel);
            Register("dicetable","!arcade dicetable [tables | open <entry> [seats] | join <table> | roll <dice> | bank [dice] | leave]", "10,000 dice at a table: 2 to 6 players race to 10,000 for the pot.", DiceTable);
            Register("holdem","!arcade holdem [tables|open <blind> <buy-in> [seats]|join <table> <buy-in>|fold|check|call|raise <to>|allin|back|leave]", "Texas hold'em at a table with other players (no-limit).", Holdem);
            Register("chess", "!arcade chess ai <easy|medium|hard> [white|black] | invite <steamId> [stake] | join <game> | board [game] | list", "Klang Chess against the computer or a player.", Chess);
            Register("move", "!arcade move <e2e4> [game]", "Klang Chess: make a move.", Move);
            Register("resign", "!arcade resign [game]", "Klang Chess: resign (or withdraw an invitation).", delegate(CommandContext c) { Play(c, delegate { return _games.ChessResign(Steam(c), Arg(c, 0)); }); });
            Register("limit", "!arcade limit [<tokens>|off]", "Show or set your daily loss limit (raising it waits 24 h).", Limit);
            Register("exclude", "!arcade exclude <1|7|30|forever>", "Exclude yourself from games with a stake (it can't be undone early).", Exclude);
            // A3: the puzzles and the weekly boards (Tower Drop and Uranium Rush are played in the panel).
            Register("hanoi", "!arcade hanoi [new | <from> <to>]", "Tower of Hanoi: move every disk to peg 3.", Hanoi);
            Register("mines", "!arcade mines [new [easy|medium|hard] | open <cell> | flag <cell>]", "Mine Sweep: open every cell without a mine.", Mines);
            Register("board", "!arcade board [snake|tower_drop|uranium_rush|hanoi|mines|casino]", "This week's leaderboards and prizes.", delegate(CommandContext c) { Play(c, delegate { return _games.Boards(Steam(c), Arg(c, 0) == null ? null : Arg(c, 0).ToLowerInvariant()); }); });
            Log("arcade-init", "bridge", "channel:" + credential.Node, "session", credential.Session, "banking", _bankingBlock ?? "pinned");
        }

        private static string Steam(CommandContext context)
        {
            return context.ActorSteamId.ToString(CultureInfo.InvariantCulture);
        }

        private static string Arg(CommandContext context, int index)
        {
            return context.Arguments.Count > index ? context.Arguments[index] : null;
        }

        private Dictionary<string, object> FetchGamesReply()
        {
            var result = _client.Get("/v1/arcade/node/games");
            return result.Outcome == BridgeOutcome.Accepted ? result.Json : null;
        }

        /// <summary>Runs a game action off the game thread and answers in chat.</summary>
        private void Play(CommandContext context, Func<GameReply> action)
        {
            if (context.IsConsole)
            {
                context.Fail("Run this as a player.");
                return;
            }

            var steam = Steam(context);
            ThreadPool.QueueUserWorkItem(delegate
            {
                GameReply reply;
                try
                {
                    reply = action();
                }
                catch (Exception error)
                {
                    reply = GameReply.Fail("internal");
                    Log("arcade-game-error", "error", error.GetType().Name + ": " + error.Message);
                }

                _wallets.Invalidate(steam);
                if (reply.Ok)
                {
                    context.Reply(reply.Text, "game");
                }
                else
                {
                    context.Fail(reply.Text, "game;" + (reply.Code ?? string.Empty));
                }
            });
        }

        private void Blackjack(CommandContext context)
        {
            long stake;
            if (context.Arguments.Count != 1 || !long.TryParse(context.Arguments[0], NumberStyles.None, CultureInfo.InvariantCulture, out stake) || stake <= 0)
            {
                Play(context, delegate { return _games.BlackjackShow(Steam(context)); });
                return;
            }

            Play(context, delegate { return _games.BlackjackDeal(Steam(context), stake, context.RequestId); });
        }

        private void Roulette(CommandContext context)
        {
            var bets = new List<KeyValuePair<string, long>>();
            var count = context.Arguments.Count;
            if (count == 0 || count % 2 != 0 || count > 16)
            {
                context.Fail("Usage: !arcade roulette <bet> <tokens> [<bet> <tokens> ...], up to 8 bets. Bets: 0-36, red, black, odd, even, low, high, dozen1-3, column1-3.");
                return;
            }

            for (var i = 0; i < count; i += 2)
            {
                long tokens;
                // L9-14 #1: a bet is 1 to 1,000,000 tokens (the Controller also caps it at the table maximum).
                if (!long.TryParse(context.Arguments[i + 1], NumberStyles.None, CultureInfo.InvariantCulture, out tokens) || tokens <= 0 || tokens > 1000000)
                {
                    context.Fail("Each bet needs a whole number of tokens from 1 to 1,000,000, for example: !arcade roulette red 10.");
                    return;
                }

                bets.Add(new KeyValuePair<string, long>(context.Arguments[i].ToLowerInvariant(), tokens));
            }

            Play(context, delegate { return _games.RouletteSpin(Steam(context), bets, context.RequestId); });
        }

        private void Reels(CommandContext context)
        {
            long stake;
            if (context.Arguments.Count != 1 || !long.TryParse(context.Arguments[0], NumberStyles.None, CultureInfo.InvariantCulture, out stake) || stake <= 0)
            {
                context.Fail("Usage: !arcade reels <stake>");
                return;
            }

            Play(context, delegate { return _games.ReelsSpin(Steam(context), stake, context.RequestId); });
        }

        private void HiLo(CommandContext context)
        {
            var steam = Steam(context);
            var verb = (Arg(context, 0) ?? string.Empty).ToLowerInvariant();
            long stake;
            if (verb == "higher" || verb == "lower" || verb == "cash" || verb == "hi" || verb == "lo")
            {
                Play(context, delegate { return _games.HiLoAct(steam, verb, context.RequestId); });
            }
            else if (long.TryParse(verb, NumberStyles.None, CultureInfo.InvariantCulture, out stake) && stake > 0)
            {
                Play(context, delegate { return _games.HiLoDeal(steam, stake, context.RequestId); });
            }
            else
            {
                Play(context, delegate { return _games.HiLoShow(steam); });
            }
        }

        private void Dice(CommandContext context)
        {
            var steam = Steam(context);
            var verb = (Arg(context, 0) ?? string.Empty).ToLowerInvariant();
            long entry;
            if (verb == "roll" || verb == "bank")
            {
                var faces = Arg(context, 1) ?? string.Empty;
                if (verb == "roll" && faces.Length == 0)
                {
                    context.Fail("Name the dice to set aside first, for example: !arcade dice roll 15.");
                    return;
                }

                Play(context, delegate { return _games.DiceAct(steam, verb + ":" + faces, context.RequestId); });
            }
            else if (long.TryParse(verb, NumberStyles.None, CultureInfo.InvariantCulture, out entry) && entry > 0)
            {
                Play(context, delegate { return _games.DiceStart(steam, entry, context.RequestId); });
            }
            else
            {
                Play(context, delegate { return _games.DiceShow(steam); });
            }
        }

        private void Wheel(CommandContext context)
        {
            var steam = Steam(context);
            var verb = (Arg(context, 0) ?? string.Empty).ToLowerInvariant();
            switch (verb)
            {
                case "wheels":
                    Play(context, delegate { return _games.Wheels(); });
                    return;
                case "open":
                case "leave":
                    Play(context, delegate { return _games.WheelSimple(steam, verb, context.RequestId); });
                    return;
                case "spin":
                    Play(context, delegate { return _games.WheelSimple(steam, "ready", context.RequestId); });
                    return;
                case "join":
                    if (Arg(context, 1) == null)
                    {
                        context.Fail("Usage: !arcade wheel join <wheel>");
                        return;
                    }

                    Play(context, delegate { return _games.WheelJoin(steam, Arg(context, 1), context.RequestId); });
                    return;
                case "bet":
                    var bets = new List<KeyValuePair<string, long>>();
                    var count = context.Arguments.Count - 1;
                    if (count <= 0 || count % 2 != 0 || count > 16)
                    {
                        context.Fail("Usage: !arcade wheel bet <bet> <tokens> [<bet> <tokens> ...], up to 8 bets.");
                        return;
                    }

                    for (var i = 1; i < context.Arguments.Count; i += 2)
                    {
                        long tokens;
                        // L9-14 #1: a bet is 1 to 1,000,000 tokens (the Controller also caps it at the table maximum).
                        if (!long.TryParse(context.Arguments[i + 1], NumberStyles.None, CultureInfo.InvariantCulture, out tokens) || tokens <= 0 || tokens > 1000000)
                        {
                            context.Fail("Each bet needs a whole number of tokens from 1 to 1,000,000.");
                            return;
                        }

                        bets.Add(new KeyValuePair<string, long>(context.Arguments[i].ToLowerInvariant(), tokens));
                    }

                    Play(context, delegate { return _games.WheelBet(steam, bets, context.RequestId); });
                    return;
                default:
                    Play(context, delegate { return _games.WheelShow(steam); });
                    return;
            }
        }

        private void DiceTable(CommandContext context)
        {
            var steam = Steam(context);
            var verb = (Arg(context, 0) ?? string.Empty).ToLowerInvariant();
            long entry;
            long seats = 2;
            switch (verb)
            {
                case "tables":
                    Play(context, delegate { return _games.DiceTables(); });
                    return;
                case "open":
                    if (!long.TryParse(Arg(context, 1), NumberStyles.None, CultureInfo.InvariantCulture, out entry)
                        || (Arg(context, 2) != null && !long.TryParse(Arg(context, 2), NumberStyles.None, CultureInfo.InvariantCulture, out seats)))
                    {
                        context.Fail("Usage: !arcade dicetable open <entry> [seats 2-6]");
                        return;
                    }

                    Play(context, delegate { return _games.DiceTableOpen(steam, entry, seats, context.RequestId); });
                    return;
                case "join":
                    if (Arg(context, 1) == null)
                    {
                        context.Fail("Usage: !arcade dicetable join <table>");
                        return;
                    }

                    Play(context, delegate { return _games.DiceTableJoin(steam, Arg(context, 1), context.RequestId); });
                    return;
                case "roll":
                case "bank":
                    var faces = Arg(context, 1) ?? string.Empty;
                    if (verb == "roll" && faces.Length == 0)
                    {
                        context.Fail("Name the dice to set aside first, for example: !arcade dicetable roll 15.");
                        return;
                    }

                    Play(context, delegate { return _games.DiceTableAct(steam, verb + ":" + faces, context.RequestId); });
                    return;
                case "leave":
                    Play(context, delegate { return _games.DiceTableLeave(steam, context.RequestId); });
                    return;
                default:
                    Play(context, delegate { return _games.DiceTableShow(steam); });
                    return;
            }
        }

        private void Holdem(CommandContext context)
        {
            var steam = Steam(context);
            var verb = (Arg(context, 0) ?? string.Empty).ToLowerInvariant();
            long first;
            long second;
            switch (verb)
            {
                case "tables":
                    Play(context, delegate { return _games.HoldemTables(); });
                    return;
                case "open":
                    long seats = 6;
                    if (!long.TryParse(Arg(context, 1), NumberStyles.None, CultureInfo.InvariantCulture, out first)
                        || !long.TryParse(Arg(context, 2), NumberStyles.None, CultureInfo.InvariantCulture, out second)
                        || (Arg(context, 3) != null && !long.TryParse(Arg(context, 3), NumberStyles.None, CultureInfo.InvariantCulture, out seats)))
                    {
                        context.Fail("Usage: !arcade holdem open <small blind> <buy-in> [seats 2-8]");
                        return;
                    }

                    Play(context, delegate { return _games.HoldemOpen(steam, first, second, seats, context.RequestId); });
                    return;
                case "join":
                    if (Arg(context, 1) == null || !long.TryParse(Arg(context, 2), NumberStyles.None, CultureInfo.InvariantCulture, out second))
                    {
                        context.Fail("Usage: !arcade holdem join <table> <buy-in>");
                        return;
                    }

                    Play(context, delegate { return _games.HoldemJoin(steam, Arg(context, 1), second, context.RequestId); });
                    return;
                case "fold":
                case "check":
                case "call":
                case "allin":
                case "back":
                    Play(context, delegate { return _games.HoldemAct(steam, verb, context.RequestId); });
                    return;
                case "raise":
                case "bet":
                    if (!long.TryParse(Arg(context, 1), NumberStyles.None, CultureInfo.InvariantCulture, out first) || first <= 0)
                    {
                        context.Fail("Usage: !arcade holdem raise <total to raise to>");
                        return;
                    }

                    Play(context, delegate { return _games.HoldemAct(steam, "raise:" + first.ToString(CultureInfo.InvariantCulture), context.RequestId); });
                    return;
                case "leave":
                    Play(context, delegate { return _games.HoldemLeave(steam, context.RequestId); });
                    return;
                default:
                    Play(context, delegate { return _games.HoldemShow(steam); });
                    return;
            }
        }

        private void Chess(CommandContext context)
        {
            var steam = Steam(context);
            var verb = (Arg(context, 0) ?? "list").ToLowerInvariant();
            long stake = 0;
            switch (verb)
            {
                case "ai":
                    Play(context, delegate { return _games.ChessAi(steam, (Arg(context, 1) ?? "easy").ToLowerInvariant(), (Arg(context, 2) ?? "white").ToLowerInvariant(), context.RequestId); });
                    return;
                case "invite":
                    if (Arg(context, 1) == null || (Arg(context, 2) != null && !long.TryParse(Arg(context, 2), NumberStyles.None, CultureInfo.InvariantCulture, out stake)))
                    {
                        context.Fail("Usage: !arcade chess invite <steamId> [stake in bought tokens]");
                        return;
                    }

                    Play(context, delegate { return _games.ChessInvite(steam, Arg(context, 1), stake, context.RequestId); });
                    return;
                case "join":
                    if (Arg(context, 1) == null)
                    {
                        context.Fail("Usage: !arcade chess join <game>");
                        return;
                    }

                    Play(context, delegate { return _games.ChessJoin(steam, Arg(context, 1), context.RequestId); });
                    return;
                case "board":
                    Play(context, delegate { return _games.ChessBoard(steam, Arg(context, 1)); });
                    return;
                case "list":
                    Play(context, delegate { return _games.ChessList(steam); });
                    return;
                default:
                    context.Fail("Usage: !arcade chess ai <easy|medium|hard> [white|black] | invite <steamId> [stake] | join <game> | board [game] | list");
                    return;
            }
        }

        private void Move(CommandContext context)
        {
            var uci = Arg(context, 0);
            if (uci == null || uci.Length < 4 || uci.Length > 5)
            {
                context.Fail("Usage: !arcade move <from><to>, for example !arcade move e2e4 (e7e8q promotes to a queen).");
                return;
            }

            Play(context, delegate { return _games.ChessMove(Steam(context), Arg(context, 1), uci.ToLowerInvariant(), context.RequestId); });
        }

        private void Limit(CommandContext context)
        {
            var value = Arg(context, 0);
            long tokens;
            if (value == null)
            {
                Play(context, delegate { return _games.Limits(Steam(context)); });
            }
            else if (value.ToLowerInvariant() == "off")
            {
                Play(context, delegate { return _games.SetLossLimit(Steam(context), null); });
            }
            else if (long.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out tokens))
            {
                Play(context, delegate { return _games.SetLossLimit(Steam(context), tokens); });
            }
            else
            {
                context.Fail("Usage: !arcade limit [<tokens>|off]");
            }
        }

        private void Exclude(CommandContext context)
        {
            var value = (Arg(context, 0) ?? string.Empty).ToLowerInvariant();
            long days;
            if (value == "forever")
            {
                Play(context, delegate { return _games.SelfExclude(Steam(context), null); });
            }
            else if (long.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out days))
            {
                Play(context, delegate { return _games.SelfExclude(Steam(context), days); });
            }
            else
            {
                context.Fail("Usage: !arcade exclude <1|7|30|forever>. It can't be undone early.");
            }
        }

        private void Hanoi(CommandContext context)
        {
            var steam = Steam(context);
            var first = (Arg(context, 0) ?? string.Empty).ToLowerInvariant();
            long from, to;
            if (first.Length == 0)
            {
                Play(context, delegate { return _games.HanoiShow(steam); });
            }
            else if (first == "new")
            {
                Play(context, delegate { return _games.Hanoi(steam, "new", 0, 0, context.RequestId); });
            }
            else if (long.TryParse(first, NumberStyles.None, CultureInfo.InvariantCulture, out from)
                     && long.TryParse(Arg(context, 1) ?? string.Empty, NumberStyles.None, CultureInfo.InvariantCulture, out to))
            {
                Play(context, delegate { return _games.Hanoi(steam, "move", from, to, context.RequestId); });
            }
            else
            {
                context.Fail("Usage: !arcade hanoi new, then !arcade hanoi <from> <to> (pegs 1 to 3).");
            }
        }

        private void Mines(CommandContext context)
        {
            var steam = Steam(context);
            var verb = (Arg(context, 0) ?? string.Empty).ToLowerInvariant();
            switch (verb)
            {
                case "":
                    Play(context, delegate { return _games.MinesShow(steam); });
                    return;
                case "new":
                    Play(context, delegate { return _games.Mines(steam, "new", (Arg(context, 1) ?? "easy").ToLowerInvariant(), null, context.RequestId); });
                    return;
                case "open":
                case "flag":
                    if (Arg(context, 1) == null)
                    {
                        context.Fail("Usage: !arcade mines " + verb + " <cell>, for example E5.");
                        return;
                    }

                    Play(context, delegate { return _games.Mines(steam, verb, null, Arg(context, 1), context.RequestId); });
                    return;
                default:
                    context.Fail("Usage: !arcade mines new [easy|medium|hard] | open <cell> | flag <cell>");
                    return;
            }
        }

        private void Register(string name, string usage, string summary, Action<CommandContext> handler)
        {
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PluginWord, name) { Usage = usage, Summary = summary, CooldownSeconds = 2 }, handler));
        }

        /// <summary>Null when the build matches the pin; otherwise why banking stays off.</summary>
        private static string PinCheck()
        {
            try
            {
                var location = typeof(MyBankingSystem).Assembly.Location;
                using (var sha = SHA256.Create())
                using (var stream = File.OpenRead(location))
                {
                    var hash = BitConverter.ToString(sha.ComputeHash(stream)).Replace("-", string.Empty).ToLowerInvariant();
                    return hash == SaveEvidence.PinnedSandboxGameSha256 ? null : "unpinned-build:" + hash.Substring(0, 12);
                }
            }
            catch (Exception error)
            {
                return "pin-error:" + error.GetType().Name;
            }
        }

        public void Update()
        {
            if (_lane == null)
            {
                return;
            }

            _frames++;
            if (!_reconcileStarted)
            {
                var session = MySession.Static;
                if (session == null || !session.Ready || MyAPIGateway.Utilities == null)
                {
                    return;
                }

                if (_readyAt < 0)
                {
                    _readyAt = _frames;
                }

                if (_frames - _readyAt < ReadyFrames)
                {
                    return;
                }

                _reconcileStarted = true;
                _checkpointPath = Path.Combine(session.CurrentPath, "Sandbox.sbc");
                if (_bankingBlock != null)
                {
                    Log("arcade-banking-closed", "reason", _bankingBlock);
                    return;
                }

                var world = _seq.Read();
                Log("arcade-world-loaded", "worldBankSeq", world.ToString(CultureInfo.InvariantCulture), "checkpoint", _checkpointPath);
                _lane.Reconcile(world);
            }

            if (_frames % 30 == 0)
            {
                _engineSaving = SaveEvidence.EngineSaving();
            }

            if (_bankingBlock == null)
            {
                _lane.GameTick(_bank, _seq);
            }
#if HEIMDALL_LAB
            if (_lab != null)
            {
                _lab.Tick();
            }
#endif
        }

        /// <summary>Worker thread: the bank_seq in the newest complete checkpoint on disk.</summary>
        private long ProbeSaved()
        {
            var path = _checkpointPath;
            if (_engineSaving || string.IsNullOrEmpty(path))
            {
                return -1;
            }

            try
            {
                using (var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
                using (var reader = new StreamReader(stream, Encoding.UTF8))
                {
                    return CheckpointSeq.Parse(reader.ReadToEnd());
                }
            }
            catch (Exception)
            {
                return -1;
            }
        }

        private void Tokens(CommandContext context)
        {
            var steam = context.ActorSteamId.ToString(CultureInfo.InvariantCulture);
            if (context.IsConsole)
            {
                context.Fail("Run this as a player.");
                return;
            }

            ThreadPool.QueueUserWorkItem(delegate
            {
                var result = _client.Get("/v1/arcade/node/players/" + steam);
                var wallet = Wallet(result);
                if (wallet == null)
                {
                    context.Fail(ArcadeText.Refusal(BankingLane.Code(result)), "wallet;" + BankingLane.Code(result));
                    return;
                }

                context.Reply(ArcadeText.Wallet(wallet) + "\nBanking here: " + BankingState() + ".", "wallet");
                var last = ArcadeText.LastNotice(wallet);
                if (last > 0)
                {
                    _client.Post("/v1/arcade/node/players/" + steam + "/notices/ack", new Dictionary<string, object> { { "upTo", last } });
                }
            });
        }

        private KeyValuePair<Dictionary<string, object>, System.Collections.IList> FetchWallet(string steam)
        {
            var wallet = Wallet(_client.Get("/v1/arcade/node/players/" + steam));
            if (wallet == null)
            {
                return new KeyValuePair<Dictionary<string, object>, System.Collections.IList>(null, null);
            }

            var history = _client.Get("/v1/arcade/node/players/" + steam + "/history?limit=" + WalletCache.HistoryRows);
            return new KeyValuePair<Dictionary<string, object>, System.Collections.IList>(wallet,
                history.Outcome == BridgeOutcome.Accepted ? BankingLane.Items(history.Json, "history") : null);
        }

        private string BankingWord()
        {
            if (_bankingBlock != null)
            {
                return "unavailable";
            }

            var state = _lane.State;
            return state == "open" ? "open" : state == "reconciling" ? "reconnecting" : "closed";
        }

        private string BankingState()
        {
            if (_bankingBlock != null)
            {
                return "unavailable on this build";
            }

            var state = _lane.State;
            return state == "open" ? "open" : state == "reconciling" ? "reconnecting" : "closed";
        }

        private void Gift(CommandContext context)
        {
            if (context.IsConsole)
            {
                context.Fail("Run this as a player.");
                return;
            }

            var body = new Dictionary<string, object> { { "requestId", context.RequestId }, { "steam", context.ActorSteamId.ToString(CultureInfo.InvariantCulture) } };
            ThreadPool.QueueUserWorkItem(delegate
            {
                // A 504 can mean the gift committed (the store finished after
                // the route's deadline): ask again with the same request ID,
                // which replays the stored receipt instead of refusing it.
                var result = _client.Post("/v1/arcade/node/gift", body);
                for (var attempt = 1; result.Outcome == BridgeOutcome.Uncertain && attempt < GiftAttempts; attempt++)
                {
                    Thread.Sleep(BankingLane.ReportRetryMilliseconds);
                    result = _client.Post("/v1/arcade/node/gift", body);
                }

                if (result.Outcome == BridgeOutcome.Uncertain)
                {
                    context.Fail("The Controller did not answer. Try !arcade gift again; it is never given twice.", "gift;uncertain");
                    return;
                }

                if (result.Outcome != BridgeOutcome.Accepted)
                {
                    context.Fail(ArcadeText.Refusal(BankingLane.Code(result)), "gift;" + BankingLane.Code(result));
                    return;
                }

                _wallets.Invalidate(body["steam"] as string);
                var receipt = result.Json["receipt"] as Dictionary<string, object>;
                context.Reply("Today's gift: +" + ArcadeText.Number(receipt, "bonus") + " free tokens.\n" + ArcadeText.Wallet(result.Json["wallet"] as Dictionary<string, object>), "gift");
            });
        }

        private void Order(CommandContext context, string kind)
        {
            long tokens;
            if (context.IsConsole)
            {
                context.Fail("Run this as a player.");
                return;
            }

            if (context.Arguments.Count != 1 || !long.TryParse(context.Arguments[0], NumberStyles.None, CultureInfo.InvariantCulture, out tokens) || tokens <= 0)
            {
                context.Fail("Usage: !arcade " + kind + " <tokens>", "usage");
                return;
            }

            if (context.ActorIdentityId == 0)
            {
                context.Fail(ArcadeText.Refusal("no-identity"), "no-identity");
                return;
            }

            if (_bankingBlock != null)
            {
                context.Fail(ArcadeText.Refusal("banking-unavailable"), "banking;" + _bankingBlock);
                return;
            }

            _lane.Order(context.RequestId, context.ActorSteamId.ToString(CultureInfo.InvariantCulture), context.ActorIdentityId, kind, tokens,
                delegate(bool ok, string text)
                {
                    _wallets.Invalidate(context.ActorSteamId.ToString(CultureInfo.InvariantCulture));
                    if (ok)
                    {
                        context.Reply(text, kind);
                    }
                    else
                    {
                        context.Fail(text, kind + ";refused");
                    }
                });
        }

        private void History(CommandContext context)
        {
            if (context.IsConsole)
            {
                context.Fail("Run this as a player.");
                return;
            }

            var steam = context.ActorSteamId.ToString(CultureInfo.InvariantCulture);
            ThreadPool.QueueUserWorkItem(delegate
            {
                var result = _client.Get("/v1/arcade/node/players/" + steam + "/history?limit=8");
                if (result.Outcome != BridgeOutcome.Accepted)
                {
                    context.Fail(ArcadeText.Refusal(BankingLane.Code(result)), "history;" + BankingLane.Code(result));
                    return;
                }

                var text = new StringBuilder("Last receipts:");
                foreach (var item in BankingLane.Items(result.Json, "history"))
                {
                    var row = item as Dictionary<string, object>;
                    if (row == null)
                    {
                        continue;
                    }

                    text.Append("\n#").Append(ArcadeText.Number(row, "receiptId")).Append(' ').Append(Convert.ToString(row["kind"], CultureInfo.InvariantCulture))
                        .Append(": free ").Append(Signed(ArcadeText.Number(row, "bonus")))
                        .Append(", bought ").Append(Signed(ArcadeText.Number(row, "cashable") + ArcadeText.Number(row, "arriving")));
                }

                context.Reply(text.ToString(), "history");
            });
        }

        private static string Signed(long value)
        {
            return (value > 0 ? "+" : string.Empty) + value.ToString(CultureInfo.InvariantCulture);
        }

        private static Dictionary<string, object> Wallet(BridgeResult result)
        {
            return result.Outcome == BridgeOutcome.Accepted && result.Json != null && result.Json.ContainsKey("wallet")
                ? result.Json["wallet"] as Dictionary<string, object>
                : null;
        }

        /// <summary>One JSON line per event to <c>HEIMDALL_ARCADE_LOG</c> (if set) and the Keen log.</summary>
        private void Log(string name, params string[] pairs)
        {
            var line = new StringBuilder("{\"event\":\"").Append(name).Append('"');
            for (var i = 0; i + 1 < pairs.Length; i += 2)
            {
                line.Append(",\"").Append(pairs[i]).Append("\":\"").Append((pairs[i + 1] ?? string.Empty).Replace("\\", "\\\\").Replace("\"", "\\\"")).Append('"');
            }

            line.Append(",\"atUnixMs\":").Append(DateTimeOffset.UtcNow.ToUnixTimeMilliseconds().ToString(CultureInfo.InvariantCulture)).Append('}');
            var text = line.ToString();
            try
            {
                VRage.Utils.MyLog.Default.WriteLineAndConsole("Heimdall.Arcade " + text);
            }
            catch (Exception)
            {
            }

            if (string.IsNullOrEmpty(_logPath))
            {
                return;
            }

            try
            {
                lock (_logGate)
                {
                    File.AppendAllText(_logPath, text + "\n", new UTF8Encoding(false));
                }
            }
            catch (Exception)
            {
            }
        }

        public void Dispose()
        {
            var domain = AppDomain.CurrentDomain;
            if (_walletSlot != null && ReferenceEquals(domain.GetData(WalletCache.Slot), _walletSlot))
            {
                domain.SetData(WalletCache.Slot, null);
            }

            _walletSlot = null;
            if (_gamesSlot != null && ReferenceEquals(domain.GetData(ArcadeGames.Slot), _gamesSlot))
            {
                domain.SetData(ArcadeGames.Slot, null);
            }

            _gamesSlot = null;
            foreach (var registration in _registrations)
            {
                registration.Dispose();
            }

            _registrations.Clear();
            if (_lane != null)
            {
                _lane.Dispose();
                _lane = null;
            }
        }

        /// <summary>The server's banking system (design T5), game thread only.</summary>
        private sealed class KeenBank : IBank
        {
            public bool TryGetBalance(long identity, out long balance)
            {
                balance = 0;
                var bank = MyBankingSystem.Static;
                MyAccountInfo info;
                if (bank == null || !bank.TryGetAccountInfo(identity, out info))
                {
                    return false;
                }

                balance = info.Balance;
                return true;
            }

            public bool Change(long identity, long delta)
            {
                return MyBankingSystem.ChangeBalance(identity, delta);
            }
        }

        /// <summary>The world-saved bank_seq (design T3): a ModAPI sandbox variable, saved in the checkpoint.</summary>
        private sealed class SandboxSeq : IWorldSeq
        {
            public long Read()
            {
                string text;
                long seq;
                return MyAPIGateway.Utilities.GetVariable(CheckpointSeq.Variable, out text) &&
                       long.TryParse(text, NumberStyles.None, CultureInfo.InvariantCulture, out seq)
                    ? seq
                    : 0;
            }

            public void Write(long seq)
            {
                MyAPIGateway.Utilities.SetVariable(CheckpointSeq.Variable, seq.ToString(CultureInfo.InvariantCulture));
            }
        }
    }
}

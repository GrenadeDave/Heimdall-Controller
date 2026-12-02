using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using System.Text;
using Heimdall.Native.Destination;

namespace Heimdall.Native.Arcade
{
    /// <summary>The answer to one game action: plain words for chat, the Controller's JSON for the panel.</summary>
    public sealed class GameReply
    {
        public bool Ok;
        public string Text;
        public string Code;
        public Dictionary<string, object> Json;

        public static GameReply Fail(string code)
        {
            return new GameReply { Ok = false, Code = code, Text = ArcadeText.Refusal(code) };
        }
    }

    /// <summary>
    /// L8 A2: the node side of the first games (heimdall/docs/ARCADE-DESIGN.md §4,
    /// §10 A2). Engine-free; every call blocks on the Controller, so callers run
    /// it on a worker thread. The Steam ID is always the authenticated player
    /// (Commands' context, or the panel's HRMP sender), never a payload field.
    /// - Blackjack and chess are played on the Controller; this relays and words the answers.
    /// - Snake is played on the client. The node keeps each run it issued (seed,
    ///   and its own clock at issue), replays the client's input log with the
    ///   shared <see cref="SnakeVerifier"/>, and reports its own score; a
    ///   client's score is never read.
    /// </summary>
    public sealed class ArcadeGames
    {
        public const string Slot = "heimdall.arcade.v1.games";
        public const string Schema = "heimdall.arcade.games.v1";
        public const int MaxRuns = 512;

        /// <summary>Runs this node is holding for a finish (tests).</summary>
        public int RunsHeld
        {
            get
            {
                lock (_gate)
                {
                    return _runs.Count;
                }
            }
        }

        private readonly BridgeClient _client;
        private readonly Func<long> _nowMs;
        private readonly Dictionary<string, IssuedRun> _runs = new Dictionary<string, IssuedRun>(StringComparer.Ordinal);
        private readonly object _gate = new object();
        /// <summary>L9-17 C: the hold'em hand number and street each player last saw here, sent with
        /// their next move so a move made for an earlier decision is refused (stale-action).</summary>
        private readonly Dictionary<string, KeyValuePair<long, string>> _holdemSeen = new Dictionary<string, KeyValuePair<long, string>>(StringComparer.Ordinal);

        private sealed class IssuedRun
        {
            public string Steam;
            public string Game;
            public string Seed;
            public string Rules;
            public long IssuedMs;
            /// <summary>The first verdict, kept so a retry (an answer lost on the way) gets the same one.</summary>
            public RunVerdict Verdict;
            public string FinishRequest;
            public GameReply Finished;
        }

        /// <summary>The node's verdict on any replayed run.</summary>
        private sealed class RunVerdict
        {
            public bool Ok;
            public string Reason;
            public int Score;
            public int Ticks;
            public string[] Flags = new string[0];
        }

        public ArcadeGames(BridgeClient client, Func<long> nowMs)
        {
            _client = client;
            _nowMs = nowMs ?? delegate { return DateTime.UtcNow.Ticks / TimeSpan.TicksPerMillisecond; };
        }

        private GameReply Call(BridgeResult result)
        {
            if (result.Outcome == BridgeOutcome.Uncertain)
            {
                return new GameReply { Ok = false, Code = "uncertain", Text = "The Controller did not answer. Try again; nothing happens twice." };
            }

            if (result.Outcome != BridgeOutcome.Accepted || result.Json == null)
            {
                return GameReply.Fail(BankingLane.Code(result));
            }

            return new GameReply { Ok = true, Json = result.Json };
        }

        private GameReply Post(string path, Dictionary<string, object> body)
        {
            return Call(_client.Post(path, body));
        }

        private GameReply Get(string path)
        {
            return Call(_client.Get(path));
        }

        private static Dictionary<string, object> Body(string requestId, string steam)
        {
            return new Dictionary<string, object> { { "requestId", requestId }, { "steam", steam } };
        }

        // ---- the list -----------------------------------------------------------

        public GameReply Games()
        {
            var reply = Get("/v1/arcade/node/games");
            if (reply.Ok)
            {
                reply.Text = GameText.Games(BankingLane.Items(reply.Json, "games")) + GameText.PrizesLine(reply.Json);
            }

            return reply;
        }

        // ---- blackjack ----------------------------------------------------------

        public GameReply BlackjackDeal(string steam, long stake, string requestId)
        {
            var body = Body(requestId, steam);
            body["stake"] = stake;
            return Worded(Post("/v1/arcade/node/blackjack/deal", body), GameText.Hand);
        }

        public GameReply BlackjackAct(string steam, string action, string requestId)
        {
            var body = Body(requestId, steam);
            body["action"] = action;
            return Worded(Post("/v1/arcade/node/blackjack/act", body), GameText.Hand);
        }

        public GameReply BlackjackShow(string steam)
        {
            var reply = Get("/v1/arcade/node/blackjack/" + steam);
            if (!reply.Ok)
            {
                return reply;
            }

            var hand = reply.Json.ContainsKey("hand") ? reply.Json["hand"] as Dictionary<string, object> : null;
            reply.Text = hand == null ? "No blackjack hand yet. Deal one with !arcade blackjack <stake>." : GameText.Hand(hand);
            return reply;
        }

        // ---- A4: Klang Roulette, Ore Reels, Hi-Lo ---------------------------------

        /// <summary>Klang Roulette: up to 8 bets on one spin (each bet text and its tokens).</summary>
        public GameReply RouletteSpin(string steam, IList<KeyValuePair<string, long>> bets, string requestId)
        {
            var body = Body(requestId, steam);
            var list = new List<object>();
            foreach (var bet in bets)
            {
                list.Add(new Dictionary<string, object> { { "bet", bet.Key }, { "tokens", bet.Value } });
            }

            body["bets"] = list;
            return Worded(Post("/v1/arcade/node/roulette/spin", body), GameText.Roulette);
        }

        public GameReply ReelsSpin(string steam, long stake, string requestId)
        {
            var body = Body(requestId, steam);
            body["stake"] = stake;
            return Worded(Post("/v1/arcade/node/reels/spin", body), GameText.Reels);
        }

        public GameReply HiLoDeal(string steam, long stake, string requestId)
        {
            var body = Body(requestId, steam);
            body["stake"] = stake;
            return Worded(Post("/v1/arcade/node/hilo/deal", body), GameText.HiLo);
        }

        public GameReply HiLoAct(string steam, string action, string requestId)
        {
            var body = Body(requestId, steam);
            body["action"] = action;
            return Worded(Post("/v1/arcade/node/hilo/act", body), GameText.HiLo);
        }

        public GameReply HiLoShow(string steam)
        {
            var reply = Get("/v1/arcade/node/hilo/" + steam);
            if (!reply.Ok)
            {
                return reply;
            }

            var hand = reply.Json.ContainsKey("hand") ? reply.Json["hand"] as Dictionary<string, object> : null;
            reply.Text = hand == null ? "No Hi-Lo hand yet. Deal one with !arcade hilo <stake>." : GameText.HiLo(hand);
            return reply;
        }

        // ---- A4: 10,000 dice ------------------------------------------------------

        public GameReply DiceStart(string steam, long entry, string requestId)
        {
            var body = Body(requestId, steam);
            body["entry"] = entry;
            return Worded(Post("/v1/arcade/node/dice/start", body), GameText.Dice);
        }

        /// <summary><paramref name="action"/>: <c>roll:&lt;faces&gt;</c> or <c>bank:&lt;faces&gt;</c>.</summary>
        public GameReply DiceAct(string steam, string action, string requestId)
        {
            var body = Body(requestId, steam);
            body["action"] = action;
            return Worded(Post("/v1/arcade/node/dice/act", body), GameText.Dice);
        }

        public GameReply DiceShow(string steam)
        {
            var reply = Get("/v1/arcade/node/dice/" + steam);
            if (!reply.Ok)
            {
                return reply;
            }

            var game = reply.Json.ContainsKey("game") ? reply.Json["game"] as Dictionary<string, object> : null;
            reply.Text = game == null ? "No game of 10,000 yet. Start one with !arcade dice <entry>." : GameText.Dice(game);
            return reply;
        }

        // ---- A4: Texas hold'em -----------------------------------------------------

        public GameReply HoldemTables()
        {
            var reply = Get("/v1/arcade/node/holdem/tables");
            if (reply.Ok)
            {
                reply.Text = GameText.HoldemTables(reply.Json);
            }

            return reply;
        }

        public GameReply HoldemOpen(string steam, long smallBlind, long buyIn, long seats, string requestId)
        {
            var body = Body(requestId, steam);
            body["smallBlind"] = smallBlind;
            body["buyIn"] = buyIn;
            body["seats"] = seats;
            return NoteHoldem(steam, Worded(Post("/v1/arcade/node/holdem/open", body), GameText.HoldemAnswer));
        }

        public GameReply HoldemJoin(string steam, string table, long buyIn, string requestId)
        {
            var body = Body(requestId, steam);
            body["table"] = table;
            body["buyIn"] = buyIn;
            return NoteHoldem(steam, Worded(Post("/v1/arcade/node/holdem/join", body), GameText.HoldemAnswer));
        }

        /// <summary><paramref name="action"/>: fold, check, call, allin or raise:&lt;to&gt;.</summary>
        public GameReply HoldemAct(string steam, string action, string requestId)
        {
            var body = Body(requestId, steam);
            body["action"] = action;
            lock (_gate)
            {
                KeyValuePair<long, string> seen;
                if (_holdemSeen.TryGetValue(steam, out seen))
                {
                    body["hand"] = seen.Key;
                    body["street"] = seen.Value;
                }
            }

            return NoteHoldem(steam, Worded(Post("/v1/arcade/node/holdem/act", body), GameText.HoldemAnswer));
        }

        /// <summary>Remember the hand and street a reply showed the player (or forget it with no hand).</summary>
        private GameReply NoteHoldem(string steam, GameReply reply)
        {
            if (reply == null || !reply.Ok || reply.Json == null || !reply.Json.ContainsKey("view"))
            {
                return reply;
            }

            var view = reply.Json["view"] as Dictionary<string, object>;
            var hand = view != null && view.ContainsKey("hand") ? view["hand"] as Dictionary<string, object> : null;
            lock (_gate)
            {
                long number;
                if (hand != null && hand.ContainsKey("number") && hand.ContainsKey("street") && hand["street"] is string
                    && long.TryParse(Convert.ToString(hand["number"], CultureInfo.InvariantCulture), NumberStyles.None, CultureInfo.InvariantCulture, out number))
                {
                    _holdemSeen[steam] = new KeyValuePair<long, string>(number, (string)hand["street"]);
                }
                else
                {
                    _holdemSeen.Remove(steam);
                }
            }

            return reply;
        }

        public GameReply HoldemLeave(string steam, string requestId)
        {
            var body = Body(requestId, steam);
            var reply = Post("/v1/arcade/node/holdem/leave", body);
            if (reply.Ok)
            {
                lock (_gate)
                {
                    _holdemSeen.Remove(steam);
                }

                reply.Text = reply.Json["returned"] == null
                    ? "You fold and leave the table when this hand ends; your chips come back then."
                    : "You leave the table: " + Convert.ToString(reply.Json["returned"], CultureInfo.InvariantCulture) + " tokens back.";
            }

            return reply;
        }

        public GameReply HoldemShow(string steam)
        {
            var reply = Get("/v1/arcade/node/holdem/" + steam);
            if (!reply.Ok)
            {
                return reply;
            }

            var view = reply.Json.ContainsKey("view") ? reply.Json["view"] as Dictionary<string, object> : null;
            reply.Text = view == null ? "You are not at a hold'em table. !arcade holdem tables, or open one: !arcade holdem open <small blind> <buy-in>." : GameText.Holdem(view, steam);
            return NoteHoldem(steam, reply);
        }

        // ---- A4: 10,000 dice pot tables ---------------------------------------------

        public GameReply DiceTables()
        {
            var reply = Get("/v1/arcade/node/dicetable/tables");
            if (reply.Ok)
            {
                var tables = BankingLane.Items(reply.Json, "tables");
                var text = new StringBuilder(tables.Count == 0 ? "No 10,000 dice tables are waiting. Open one: !arcade dicetable open <entry> [seats 2-6]." : "10,000 dice tables:");
                foreach (var item in tables)
                {
                    var table = item as Dictionary<string, object>;
                    if (table != null)
                    {
                        text.Append("\n").Append(Convert.ToString(table["table"], CultureInfo.InvariantCulture)).Append(": entry ").Append(Convert.ToString(table["entry"], CultureInfo.InvariantCulture))
                            .Append(", ").Append(Convert.ToString(table["taken"], CultureInfo.InvariantCulture)).Append(" of ").Append(Convert.ToString(table["seats"], CultureInfo.InvariantCulture)).Append(" seats");
                    }
                }

                reply.Text = text.ToString();
            }

            return reply;
        }

        public GameReply DiceTableOpen(string steam, long entry, long seats, string requestId)
        {
            var body = Body(requestId, steam);
            body["entry"] = entry;
            body["seats"] = seats;
            return Worded(Post("/v1/arcade/node/dicetable/open", body), GameText.DiceTableAnswer);
        }

        public GameReply DiceTableJoin(string steam, string table, string requestId)
        {
            var body = Body(requestId, steam);
            body["table"] = table;
            return Worded(Post("/v1/arcade/node/dicetable/join", body), GameText.DiceTableAnswer);
        }

        public GameReply DiceTableAct(string steam, string action, string requestId)
        {
            var body = Body(requestId, steam);
            body["action"] = action;
            return Worded(Post("/v1/arcade/node/dicetable/act", body), GameText.DiceTableAnswer);
        }

        public GameReply DiceTableLeave(string steam, string requestId)
        {
            var reply = Post("/v1/arcade/node/dicetable/leave", Body(requestId, steam));
            if (reply.Ok)
            {
                reply.Text = reply.Json["refunded"] == null
                    ? "You leave the game and forfeit your entry."
                    : "You leave the table: your entry of " + Convert.ToString(reply.Json["refunded"], CultureInfo.InvariantCulture) + " tokens is back.";
            }

            return reply;
        }

        public GameReply DiceTableShow(string steam)
        {
            var reply = Get("/v1/arcade/node/dicetable/" + steam);
            if (!reply.Ok)
            {
                return reply;
            }

            var view = reply.Json.ContainsKey("view") ? reply.Json["view"] as Dictionary<string, object> : null;
            reply.Text = view == null ? "You are not at a 10,000 dice table. !arcade dicetable tables, or open one: !arcade dicetable open <entry> [seats]." : GameText.DiceTable(view);
            return reply;
        }

        // ---- A4: Klang Roulette's shared wheel -----------------------------------

        public GameReply Wheels()
        {
            var reply = Get("/v1/arcade/node/wheel/wheels");
            if (reply.Ok)
            {
                var wheels = BankingLane.Items(reply.Json, "wheels");
                var text = new StringBuilder(wheels.Count == 0 ? "No roulette wheels are open. Open one: !arcade wheel open." : "Klang Roulette wheels:");
                foreach (var item in wheels)
                {
                    var wheel = item as Dictionary<string, object>;
                    if (wheel != null)
                    {
                        text.Append("\n").Append(Convert.ToString(wheel["wheel"], CultureInfo.InvariantCulture)).Append(": ")
                            .Append(Convert.ToString(wheel["seats"], CultureInfo.InvariantCulture)).Append(" of 8 seats").Append((bool)wheel["betting"] ? ", betting now" : string.Empty);
                    }
                }

                reply.Text = text.ToString();
            }

            return reply;
        }

        /// <summary><paramref name="what"/>: open, ready or leave.</summary>
        public GameReply WheelSimple(string steam, string what, string requestId)
        {
            var reply = Worded(Post("/v1/arcade/node/wheel/" + what, Body(requestId, steam)), GameText.WheelAnswer);
            if (reply.Ok && what == "leave")
            {
                reply.Text = "You leave the wheel. Bets you placed still settle on the spin.";
            }

            return reply;
        }

        public GameReply WheelJoin(string steam, string wheel, string requestId)
        {
            var body = Body(requestId, steam);
            body["wheel"] = wheel;
            return Worded(Post("/v1/arcade/node/wheel/join", body), GameText.WheelAnswer);
        }

        public GameReply WheelBet(string steam, IList<KeyValuePair<string, long>> bets, string requestId)
        {
            var body = Body(requestId, steam);
            var list = new List<object>();
            foreach (var bet in bets)
            {
                list.Add(new Dictionary<string, object> { { "bet", bet.Key }, { "tokens", bet.Value } });
            }

            body["bets"] = list;
            return Worded(Post("/v1/arcade/node/wheel/bet", body), GameText.WheelAnswer);
        }

        public GameReply WheelShow(string steam)
        {
            var reply = Get("/v1/arcade/node/wheel/" + steam);
            if (!reply.Ok)
            {
                return reply;
            }

            var view = reply.Json.ContainsKey("view") ? reply.Json["view"] as Dictionary<string, object> : null;
            reply.Text = view == null ? "You are not at a roulette wheel. !arcade wheel wheels, or open one: !arcade wheel open." : GameText.Wheel(view);
            return reply;
        }

        // ---- chess --------------------------------------------------------------

        public GameReply ChessAi(string steam, string level, string color, string requestId)
        {
            var body = Body(requestId, steam);
            body["level"] = level;
            body["color"] = color;
            return Worded(Post("/v1/arcade/node/chess/ai", body), GameText.RoomOf);
        }

        public GameReply ChessInvite(string steam, string opponent, long stake, string requestId)
        {
            var body = Body(requestId, steam);
            body["opponent"] = opponent;
            body["stake"] = stake;
            return Worded(Post("/v1/arcade/node/chess/invite", body), GameText.RoomOf);
        }

        public GameReply ChessJoin(string steam, string room, string requestId)
        {
            return Worded(Post("/v1/arcade/node/chess/" + room + "/join", Body(requestId, steam)), GameText.RoomOf);
        }

        /// <summary>A move in <paramref name="room"/>, or in the player's game where it is their turn.</summary>
        public GameReply ChessMove(string steam, string room, string uci, string requestId)
        {
            room = room ?? CurrentRoom(steam, true);
            if (room == null)
            {
                return GameReply.Fail("no-room");
            }

            var body = Body(requestId, steam);
            body["uci"] = uci;
            return Worded(Post("/v1/arcade/node/chess/" + room + "/move", body), GameText.RoomOf);
        }

        public GameReply ChessBoard(string steam, string room)
        {
            room = room ?? CurrentRoom(steam, false);
            if (room == null)
            {
                return GameReply.Fail("no-room");
            }

            return Worded(Get("/v1/arcade/node/chess/" + room + "?steam=" + steam), GameText.RoomOf);
        }

        public GameReply ChessResign(string steam, string room)
        {
            room = room ?? CurrentRoom(steam, false);
            if (room == null)
            {
                return GameReply.Fail("no-room");
            }

            return Worded(Post("/v1/arcade/node/chess/" + room + "/resign", new Dictionary<string, object> { { "steam", steam } }), GameText.RoomOf);
        }

        public GameReply ChessList(string steam)
        {
            var reply = Get("/v1/arcade/node/players/" + steam + "/chess");
            if (reply.Ok)
            {
                reply.Text = GameText.Rooms(BankingLane.Items(reply.Json, "rooms"), reply.Json.ContainsKey("rating") ? reply.Json["rating"] as Dictionary<string, object> : null);
            }

            return reply;
        }

        /// <summary>The player's newest game still on (with <paramref name="theirTurn"/>, one where it is their move first).</summary>
        private string CurrentRoom(string steam, bool theirTurn)
        {
            var reply = Get("/v1/arcade/node/players/" + steam + "/chess");
            if (!reply.Ok)
            {
                return null;
            }

            string playing = null;
            foreach (var item in BankingLane.Items(reply.Json, "rooms"))
            {
                var room = item as Dictionary<string, object>;
                if (room == null || Convert.ToString(room["state"], CultureInfo.InvariantCulture) != "playing")
                {
                    continue;
                }

                var id = Convert.ToString(room["room"], CultureInfo.InvariantCulture);
                if (theirTurn && room.ContainsKey("yourTurn") && Convert.ToBoolean(room["yourTurn"], CultureInfo.InvariantCulture))
                {
                    return id;
                }

                playing = playing ?? id;
            }

            return playing;
        }

        // ---- limits -------------------------------------------------------------

        /// <summary><paramref name="tokens"/>: a number, or null to remove the limit (after 24 h).</summary>
        public GameReply SetLossLimit(string steam, long? tokens)
        {
            var body = new Dictionary<string, object> { { "lossLimit", tokens.HasValue ? (object)tokens.Value : null } };
            return Worded(Post("/v1/arcade/node/players/" + steam + "/limits", body), GameText.LimitsOf);
        }

        public GameReply Limits(string steam)
        {
            return Worded(Get("/v1/arcade/node/players/" + steam + "/limits"), GameText.LimitsOf);
        }

        /// <summary><paramref name="days"/>: 1, 7 or 30, or null for good.</summary>
        public GameReply SelfExclude(string steam, long? days)
        {
            var body = new Dictionary<string, object> { { "days", days.HasValue ? (object)days.Value : null } };
            return Worded(Post("/v1/arcade/node/players/" + steam + "/exclude", body), GameText.LimitsOf);
        }

        // ---- replayed runs (snake, Tower Drop, Uranium Rush) ------------------------

        /// <summary>Issue a snake run (A2); <see cref="RunStart"/> for any replayed game.</summary>
        public GameReply SnakeStart(string steam, string requestId)
        {
            return RunStart(steam, "snake", requestId);
        }

        /// <summary>A2's snake finish; <see cref="RunFinish"/> handles every replayed game.</summary>
        public GameReply SnakeFinish(string steam, string run, string log, string requestId)
        {
            return RunFinish(steam, run, log, requestId);
        }

        /// <summary>The replayed games and their titles (A3).</summary>
        public static string RunTitle(string game)
        {
            switch (game)
            {
                case "snake": return "Snake";
                case "tower_drop": return "Tower Drop";
                case "uranium_rush": return "Uranium Rush";
                default: return null;
            }
        }

        /// <summary>Issue a run: the client plays it with <c>seed</c> and sends back the input log.</summary>
        public GameReply RunStart(string steam, string game, string requestId)
        {
            if (RunTitle(game) == null)
            {
                return GameReply.Fail("no-game");
            }

            var body = Body(requestId, steam);
            body["game"] = game;
            var reply = Post("/v1/arcade/node/runs/start", body);
            if (!reply.Ok)
            {
                return reply;
            }

            var run = Convert.ToString(reply.Json["run"], CultureInfo.InvariantCulture);
            lock (_gate)
            {
                // One open run per player (L9-06 #2), across games: the Controller
                // has ended the player's previous run, so forget it here too. A
                // replayed start answers the same run, which stays.
                var stale = new List<string>();
                foreach (var pair in _runs)
                {
                    if (pair.Value.Steam == steam && pair.Key != run)
                    {
                        stale.Add(pair.Key);
                    }
                }

                foreach (var key in stale)
                {
                    _runs.Remove(key);
                }

                // Full: drop the oldest run, never everyone's.
                while (_runs.Count >= MaxRuns && !_runs.ContainsKey(run))
                {
                    string oldest = null;
                    var oldestMs = long.MaxValue;
                    foreach (var pair in _runs)
                    {
                        if (pair.Value.IssuedMs < oldestMs)
                        {
                            oldestMs = pair.Value.IssuedMs;
                            oldest = pair.Key;
                        }
                    }

                    _runs.Remove(oldest);
                }

                // The node's own clock at issue: the replay is checked against the time it saw pass.
                if (!_runs.ContainsKey(run))
                {
                    _runs[run] = new IssuedRun
                    {
                        Steam = steam,
                        Game = game,
                        Seed = Convert.ToString(reply.Json["seed"], CultureInfo.InvariantCulture),
                        Rules = Convert.ToString(reply.Json["rulesVersion"], CultureInfo.InvariantCulture),
                        IssuedMs = _nowMs()
                    };
                }
            }

            reply.Text = RunTitle(game) + " run " + run + " started. Good luck.";
            return reply;
        }

        /// <summary>The node's own replay of a run, by its game.</summary>
        private static RunVerdict Replay(IssuedRun issued, string log, long nowMs)
        {
            var verdict = new RunVerdict();
            switch (issued.Game)
            {
                case "tower_drop":
                    {
                        var v = TowerDropVerifier.Verify(issued.Seed, issued.Rules, log, issued.IssuedMs, nowMs);
                        verdict.Ok = v.Ok; verdict.Reason = v.Reason; verdict.Score = v.Score; verdict.Ticks = v.Ticks; verdict.Flags = v.Flags;
                        break;
                    }

                case "uranium_rush":
                    {
                        var v = UraniumRushVerifier.Verify(issued.Seed, issued.Rules, log, issued.IssuedMs, nowMs);
                        verdict.Ok = v.Ok; verdict.Reason = v.Reason; verdict.Score = v.Score; verdict.Ticks = v.Ticks; verdict.Flags = v.Flags;
                        break;
                    }

                default:
                    {
                        var v = SnakeVerifier.Verify(issued.Seed, issued.Rules, log, issued.IssuedMs, nowMs);
                        verdict.Ok = v.Ok; verdict.Reason = v.Reason; verdict.Score = v.Score; verdict.Ticks = v.Ticks; verdict.Flags = v.Flags;
                        break;
                    }
            }

            return verdict;
        }

        /// <summary>
        /// Replay the client's log, then report the node's own verdict, score and
        /// bot flags. Safe to retry: the first verdict and request ID are kept, so
        /// a retry after a lost answer reports the same run once (the Controller
        /// replays it).
        /// </summary>
        public GameReply RunFinish(string steam, string run, string log, string requestId)
        {
            IssuedRun issued;
            lock (_gate)
            {
                if (run == null || !_runs.TryGetValue(run, out issued) || issued.Steam != steam)
                {
                    return GameReply.Fail("no-run");
                }

                if (issued.Finished != null)
                {
                    return issued.Finished;
                }

                if (issued.Verdict == null)
                {
                    issued.Verdict = Replay(issued, log ?? string.Empty, _nowMs());
                    issued.FinishRequest = requestId;
                }
            }

            var verdict = issued.Verdict;
            var body = Body(issued.FinishRequest, steam);
            body["verified"] = verdict.Ok;
            body["reason"] = verdict.Ok ? string.Empty : verdict.Reason;
            body["score"] = verdict.Ok ? verdict.Score : 0;
            body["ticks"] = verdict.Ok ? verdict.Ticks : 0;
            body["flags"] = verdict.Ok ? verdict.Flags : new string[0];
            if (verdict.Ok)
            {
                // L9-12 A3, L9-13 #2: the Controller replays every game itself (a log the
                // node verified is at most 32 KB). Without it the run is flagged not-replayed.
                body["log"] = log ?? string.Empty;
            }
            var reply = Post("/v1/arcade/node/runs/" + run + "/finish", body);
            if (!reply.Ok)
            {
                // Uncertain: keep the run and its verdict for the retry. Refused: it's settled either way.
                if (reply.Code != "uncertain")
                {
                    lock (_gate)
                    {
                        issued.Finished = reply;
                    }
                }

                return reply;
            }

            reply.Text = GameText.RunResult(RunTitle(issued.Game), reply.Json);
            lock (_gate)
            {
                issued.Finished = reply;
            }

            return reply;
        }

        // ---- puzzles (Tower of Hanoi, Mine Sweep) and the boards -------------------

        /// <summary>Tower of Hanoi: <c>new</c>, or <c>move</c> from peg <paramref name="from"/> to <paramref name="to"/> (1 to 3).</summary>
        public GameReply Hanoi(string steam, string action, long from, long to, string requestId)
        {
            var body = Body(requestId, steam);
            body["action"] = action;
            body["from"] = from;
            body["to"] = to;
            return Worded(Post("/v1/arcade/node/hanoi", body), GameText.Hanoi);
        }

        public GameReply HanoiShow(string steam)
        {
            var reply = Get("/v1/arcade/node/hanoi/" + steam);
            if (reply.Ok)
            {
                var puzzle = reply.Json.ContainsKey("puzzle") ? reply.Json["puzzle"] as Dictionary<string, object> : null;
                reply.Text = puzzle == null ? "No Tower of Hanoi game yet. Start one with !arcade hanoi new." : GameText.Hanoi(puzzle);
            }

            return reply;
        }

        /// <summary>Mine Sweep: <c>new</c> (level easy, medium or hard), <c>open</c> or <c>flag</c> a cell such as B4.</summary>
        public GameReply Mines(string steam, string action, string level, string cell, string requestId)
        {
            var body = Body(requestId, steam);
            body["action"] = action;
            body["level"] = level ?? "easy";
            body["cell"] = cell ?? string.Empty;
            return Worded(Post("/v1/arcade/node/mines", body), GameText.Mines);
        }

        public GameReply MinesShow(string steam)
        {
            var reply = Get("/v1/arcade/node/mines/" + steam);
            if (reply.Ok)
            {
                var puzzle = reply.Json.ContainsKey("puzzle") ? reply.Json["puzzle"] as Dictionary<string, object> : null;
                reply.Text = puzzle == null ? "No Mine Sweep game yet. Start one with !arcade mines new easy." : GameText.Mines(puzzle);
            }

            return reply;
        }

        /// <summary>This week's boards (<paramref name="board"/>: one board's top 10, else the top 3 of each).</summary>
        public GameReply Boards(string steam, string board)
        {
            var reply = Get("/v1/arcade/node/players/" + steam + "/boards?rows=" + (board == null ? "3" : "10"));
            if (reply.Ok)
            {
                reply.Text = GameText.Boards(reply.Json, board);
            }

            return reply;
        }
        // ---- the panel's slot ---------------------------------------------------

        /// <summary>
        /// The panel's entry (<see cref="Slot"/> =
        /// <c>Func&lt;string steamId, string op, IDictionary&lt;string, object&gt; args, IDictionary&lt;string, object&gt;&gt;</c>).
        /// Only what has no chat form: <c>games</c>, <c>snake.start</c>,
        /// <c>snake.finish {run, log}</c> (a log is up to 32 KB, longer than a
        /// command argument), and A3's <c>run.start {game}</c> and
        /// <c>run.finish {run, log}</c> for any replayed game (snake,
        /// tower_drop, uranium_rush) and <c>boards {board?}</c> (this week's
        /// boards with the player's place). Everything else (blackjack, chess,
        /// limits, Tower of Hanoi, Mine Sweep) goes
        /// through Commands' invoke as its <c>ext.arcade.*</c> command, so it gets
        /// the same ranks, cooldowns and audit as chat. Blocks on the Controller
        /// (one attempt, at most 8 s in the plugin): call it from a worker thread,
        /// never the game thread. <c>snake.start</c> takes <c>requestId</c>
        /// (32 hex), so a retry never issues twice; <c>snake.finish</c> may be
        /// retried and answers the first verdict again. Answer:
        /// <c>{schema, ok, code, text, data}</c>.
        /// </summary>
        public IDictionary<string, object> Invoke(string steam, string op, IDictionary<string, object> args)
        {
            ulong parsed;
            if (string.IsNullOrEmpty(steam) || !ulong.TryParse(steam, NumberStyles.None, CultureInfo.InvariantCulture, out parsed) || parsed == 0)
            {
                return Answer(GameReply.Fail("invalid-steam"));
            }

            args = args ?? new Dictionary<string, object>();
            var request = Arg(args, "requestId") ?? BankingLane.NewRequestId();
            GameReply reply;
            switch (op)
            {
                case "games": reply = Games(); break;
                case "snake.start": reply = SnakeStart(steam, request); break;
                case "snake.finish": reply = SnakeFinish(steam, Arg(args, "run"), Arg(args, "log"), request); break;
                case "run.start": reply = RunStart(steam, Arg(args, "game"), request); break;
                case "run.finish": reply = RunFinish(steam, Arg(args, "run"), Arg(args, "log"), request); break;
                case "boards": reply = Boards(steam, Arg(args, "board")); break;
                default: reply = GameReply.Fail("unknown-op"); break;
            }

            return Answer(reply);
        }

        private static IDictionary<string, object> Answer(GameReply reply)
        {
            return new Dictionary<string, object>
            {
                { "schema", Schema }, { "ok", reply.Ok }, { "code", reply.Code ?? string.Empty },
                { "text", reply.Text ?? string.Empty }, { "data", reply.Json }
            };
        }

        private static string Arg(IDictionary<string, object> args, string key)
        {
            object value;
            return args.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : null;
        }

        private static long? Long(IDictionary<string, object> args, string key)
        {
            long value;
            var text = Arg(args, key);
            return text != null && long.TryParse(text, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out value) ? (long?)value : null;
        }

        private static GameReply Worded(GameReply reply, Func<Dictionary<string, object>, string> words)
        {
            if (reply.Ok)
            {
                reply.Text = words(reply.Json);
            }

            return reply;
        }
    }

    /// <summary>The node's games list for the panel's wallet snapshot (<c>games</c>), cached for 30 s.</summary>
    public sealed class GamesList
    {
        public const long FreshMs = 30000;
        public Func<IList> Fetch;
        /// <summary>
        /// The node games route's whole answer, used instead of <see cref="Fetch"/> when set:
        /// it also gives <see cref="PrizesThisWeek"/> (L7's Games page, from the same fetch).
        /// </summary>
        public Func<Dictionary<string, object>> FetchReply;
        public Func<long> NowMs = delegate { return DateTime.UtcNow.Ticks / TimeSpan.TicksPerMillisecond; };
        private IList _games;
        private bool? _prizes;

        /// <summary>The owner's prize switch as of the last fetch; null when unknown.</summary>
        public bool? PrizesThisWeek
        {
            get
            {
                lock (_gate)
                {
                    return _prizes;
                }
            }
        }
        private long _fetchedMs = long.MinValue / 2;
        private readonly object _gate = new object();

        /// <summary>The cached list (fetching when stale); null when it was never available.</summary>
        public IList Get()
        {
            lock (_gate)
            {
                if (_games != null && NowMs() - _fetchedMs < FreshMs)
                {
                    return _games;
                }
            }

            IList fresh;
            bool? prizes = null;
            if (FetchReply != null)
            {
                var reply = FetchReply();
                fresh = reply == null ? null : BankingLane.Items(reply, "games");
                object value;
                if (reply != null && reply.TryGetValue("prizesThisWeek", out value) && value is bool)
                {
                    prizes = (bool)value;
                }
            }
            else
            {
                fresh = Fetch == null ? null : Fetch();
            }

            lock (_gate)
            {
                if (fresh != null)
                {
                    _games = Rows(fresh);
                    _prizes = prizes;
                    _fetchedMs = NowMs();
                }

                return _games;
            }
        }

        /// <summary>Only the panel's five fields, as plain strings.</summary>
        public static IList Rows(IList games)
        {
            var rows = new List<object>();
            foreach (var item in games)
            {
                var game = item as Dictionary<string, object>;
                if (game == null)
                {
                    continue;
                }

                rows.Add(new Dictionary<string, object>
                {
                    { "id", Text(game, "id") }, { "title", Text(game, "title") }, { "category", Text(game, "category") },
                    { "players", Text(game, "players") }, { "play", Text(game, "play") }, { "state", Text(game, "state") }
                });
            }

            return rows;
        }

        private static string Text(Dictionary<string, object> row, string key)
        {
            object value;
            return row.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
        }
    }

    /// <summary>Plain chat words for the games' answers.</summary>
    public static class GameText
    {
        private static string Str(Dictionary<string, object> json, string key)
        {
            object value;
            return json != null && json.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
        }

        private static string Join(object list)
        {
            var items = list as IList;
            if (items == null)
            {
                var array = list as object[];
                items = array;
            }

            if (items == null)
            {
                return string.Empty;
            }

            var parts = new List<string>();
            foreach (var item in items)
            {
                parts.Add(Convert.ToString(item, CultureInfo.InvariantCulture));
            }

            return string.Join(" ", parts.ToArray());
        }

        /// <summary>"Prizes this week: on/off" (the owner's switch), when the Controller says.</summary>
        public static string PrizesLine(Dictionary<string, object> json)
        {
            if (json == null || !json.ContainsKey("prizesThisWeek") || json["prizesThisWeek"] == null)
            {
                return string.Empty;
            }

            return "\nPrizes this week: " + (Convert.ToBoolean(json["prizesThisWeek"], CultureInfo.InvariantCulture) ? "on" : "off");
        }

        public static string Games(IList games)
        {
            var text = new StringBuilder("Arcade games here:");
            foreach (var item in games)
            {
                var game = item as Dictionary<string, object>;
                if (game == null)
                {
                    continue;
                }

                text.Append("\n").Append(Str(game, "title")).Append(" (").Append(Str(game, "category")).Append(", ")
                    .Append(Str(game, "players")).Append(Str(game, "players") == "1" ? " player" : " players").Append("): ")
                    .Append(Str(game, "state") == "open" ? "open" : "closed");
            }

            return text.ToString();
        }

        /// <summary>A blackjack answer (deal, act or show).</summary>
        public static string Hand(Dictionary<string, object> json)
        {
            var hand = json != null && json.ContainsKey("hand") ? json["hand"] as Dictionary<string, object> : null;
            var text = new StringBuilder("Blackjack (stake ").Append(Str(json, "stake")).Append("):\n");
            text.Append("You: ").Append(Join(hand == null ? null : hand["player"])).Append(" = ").Append(Str(hand, "playerTotal"));
            text.Append("\nDealer: ").Append(Join(hand == null ? null : hand["dealer"])).Append(" = ").Append(Str(hand, "dealerTotal"));
            var settled = json != null && json.ContainsKey("settled") ? json["settled"] as Dictionary<string, object> : null;
            if (settled == null)
            {
                text.Append("\n!arcade hit or !arcade stand");
                return text.ToString();
            }

            text.Append("\n").Append(Result(Str(hand, "result"))).Append(" Back to you: ").Append(Str(settled, "payout")).Append(" tokens.");
            if (Str(settled, "seed").Length > 0)
            {
                text.Append("\nRound ").Append(Str(json, "round")).Append(", seed ").Append(Str(settled, "seed")).Append(" (commit ").Append(Str(json, "commit")).Append(").");
            }

            return text.ToString();
        }

        /// <summary>A Klang Roulette spin.</summary>
        public static string Roulette(Dictionary<string, object> json)
        {
            var settled = json != null && json.ContainsKey("settled") ? json["settled"] as Dictionary<string, object> : null;
            var text = new StringBuilder("Klang Roulette: the ball lands on ").Append(Str(json, "pocket")).Append(' ').Append(Str(json, "colour")).Append('.');
            text.Append("\nYour bets:");
            foreach (var item in BankingLane.Items(json, "bets"))
            {
                var bet = item as Dictionary<string, object>;
                if (bet != null)
                {
                    text.Append(' ').Append(Str(bet, "bet")).Append(' ').Append(Str(bet, "tokens")).Append(';');
                }
            }

            var winning = Texts(BankingLane.Items(json, "winning"));
            text.Append(winning.Length == 0 ? "\nNo winning bet." : "\nWinning: " + string.Join(", ", winning) + ".");
            text.Append(" Back to you: ").Append(Str(settled, "payout")).Append(" of ").Append(Str(settled, "stake")).Append(" tokens.");
            AppendReveal(text, json, settled);
            return text.ToString();
        }

        /// <summary>An Ore Reels spin.</summary>
        public static string Reels(Dictionary<string, object> json)
        {
            var settled = json != null && json.ContainsKey("settled") ? json["settled"] as Dictionary<string, object> : null;
            var text = new StringBuilder("Ore Reels: ").Append(string.Join(" | ", Texts(BankingLane.Items(json, "line")))).Append('.');
            var times = Str(json, "times");
            text.Append(times == "0" ? " No win." : " Pays " + times + " times the stake: " + Str(settled, "payout") + " tokens.");
            AppendReveal(text, json, settled);
            return text.ToString();
        }

        /// <summary>A Hi-Lo answer (deal, call, cash or show).</summary>
        public static string HiLo(Dictionary<string, object> json)
        {
            var hand = json != null && json.ContainsKey("hand") ? json["hand"] as Dictionary<string, object> : null;
            var settled = json != null && json.ContainsKey("settled") ? json["settled"] as Dictionary<string, object> : null;
            var text = new StringBuilder("Hi-Lo (stake ").Append(Str(json, "stake")).Append("): ");
            text.Append(string.Join(" ", Texts(BankingLane.Items(hand, "cards")))).Append(". Showing ").Append(Str(hand, "showing"));
            text.Append(", ").Append(Str(hand, "calls")).Append(" right call(s), x").Append(Times(hand, "multiplierPpm")).Append('.');
            var ended = Str(hand, "ended");
            if (ended == "lost")
            {
                text.Append("\nWrong call: the stake is lost.");
            }
            else if (ended == "cashed")
            {
                text.Append("\nCashed out: ").Append(Str(settled, "payout")).Append(" tokens back.");
            }
            else
            {
                text.Append("\nHigher pays x").Append(Times(hand, "nextIfHigher")).Append(" (").Append(Str(hand, "higher")).Append(" of ").Append(Str(hand, "remaining"))
                    .Append(" cards), lower x").Append(Times(hand, "nextIfLower")).Append(" (").Append(Str(hand, "lower")).Append("). !arcade hilo higher, lower or cash");
            }

            AppendReveal(text, json, settled);
            return text.ToString();
        }

        /// <summary>A game of 10,000 (start, roll, bank or show).</summary>
        public static string Dice(Dictionary<string, object> json)
        {
            var dice = json != null && json.ContainsKey("dice") ? json["dice"] as Dictionary<string, object> : null;
            var settled = json != null && json.ContainsKey("settled") ? json["settled"] as Dictionary<string, object> : null;
            var text = new StringBuilder("10,000 dice (entry ").Append(Str(json, "entry")).Append("): turn ").Append(Str(dice, "turn"))
                .Append(", banked ").Append(Str(dice, "banked")).Append(", this turn ").Append(Str(dice, "turnPoints")).Append('.');
            var farkled = dice != null && dice.ContainsKey("farkled") ? dice["farkled"] as System.Collections.IList : null;
            if (farkled != null)
            {
                text.Append("\nFarkle (").Append(string.Join(" ", Texts(farkled))).Append("): that turn scored nothing.");
            }

            if (Str(dice, "over") == "True" || Str(dice, "over") == "true")
            {
                var won = Str(dice, "won") == "True" || Str(dice, "won") == "true";
                text.Append(won ? "\n10,000 in " + Str(dice, "turn") + " turns. " : "\nOut of turns. ").Append("Back to you: ").Append(Str(settled, "payout")).Append(" tokens.");
            }
            else
            {
                text.Append("\nRoll: ").Append(string.Join(" ", Texts(BankingLane.Items(dice, "roll")))).Append(". Set aside:");
                var shown = 0;
                foreach (var item in BankingLane.Items(dice, "choices"))
                {
                    var choice = item as Dictionary<string, object>;
                    if (choice == null || shown++ == 4)
                    {
                        break;
                    }

                    text.Append(' ').Append(string.Join(string.Empty, Texts(BankingLane.Items(choice, "dice")))).Append(" (").Append(Str(choice, "points")).Append(");");
                }

                text.Append("\n!arcade dice roll <dice> to set them aside and roll the rest, or !arcade dice bank [dice].");
            }

            AppendReveal(text, json, settled);
            return text.ToString();
        }

        /// <summary>The open hold'em tables.</summary>
        public static string HoldemTables(Dictionary<string, object> json)
        {
            var tables = BankingLane.Items(json, "tables");
            if (tables.Count == 0)
            {
                return "No hold'em tables are open. Open one: !arcade holdem open <small blind> <buy-in>.";
            }

            var text = new StringBuilder("Hold'em tables:");
            foreach (var item in tables)
            {
                var table = item as Dictionary<string, object>;
                if (table != null)
                {
                    text.Append("\n").Append(Str(table, "table")).Append(": blinds ").Append(Str(table, "smallBlind")).Append('/').Append(Str(table, "bigBlind"))
                        .Append(", ").Append(Str(table, "taken")).Append(" of ").Append(Str(table, "seats")).Append(" seats, buy-in ").Append(Str(table, "minBuyIn")).Append('-').Append(Str(table, "maxBuyIn"));
                }
            }

            return text.Append("\n!arcade holdem join <table> <buy-in>").ToString();
        }

        /// <summary>An answer that carries the player's view of their table.</summary>
        public static string HoldemAnswer(Dictionary<string, object> json)
        {
            var view = json != null && json.ContainsKey("view") ? json["view"] as Dictionary<string, object> : null;
            return Holdem(view, null);
        }

        /// <summary>A hold'em table as the player sees it.</summary>
        public static string Holdem(Dictionary<string, object> view, string steam)
        {
            var text = new StringBuilder("Hold'em ").Append(Str(view, "table")).Append(" (blinds ").Append(Str(view, "smallBlind")).Append('/').Append(Str(view, "bigBlind")).Append(')');
            var hand = view != null && view.ContainsKey("hand") ? view["hand"] as Dictionary<string, object> : null;
            if (hand != null)
            {
                text.Append(", hand ").Append(Str(hand, "number")).Append(' ').Append(Str(hand, "street")).Append(": board ")
                    .Append(BankingLane.Items(hand, "board").Count == 0 ? "-" : string.Join(" ", Texts(BankingLane.Items(hand, "board"))))
                    .Append(", pot ").Append(Str(hand, "pot")).Append('.');
            }
            else
            {
                text.Append(": waiting for players.");
            }

            foreach (var item in BankingLane.Items(view, "seats"))
            {
                var seat = item as Dictionary<string, object>;
                if (seat == null || seat.ContainsKey("empty"))
                {
                    continue;
                }

                text.Append("\n").Append(Str(seat, "seat")).Append(": ").Append(Str(seat, "steam")).Append(' ').Append(Str(seat, "stack"));
                if (Str(seat, "bet") != "0")
                {
                    text.Append(" (bet ").Append(Str(seat, "bet")).Append(')');
                }

                if (IsTrue(seat, "button")) text.Append(" [button]");
                if (IsTrue(seat, "folded")) text.Append(" folded");
                if (IsTrue(seat, "allIn")) text.Append(" all-in");
                if (IsTrue(seat, "sittingOut")) text.Append(" sitting out");
                if (IsTrue(seat, "toAct")) text.Append(" <- to act");
                var hole = BankingLane.Items(seat, "hole");
                if (hole.Count > 0)
                {
                    text.Append(" | your cards ").Append(string.Join(" ", Texts(hole)));
                }
            }

            var legal = Texts(BankingLane.Items(view, "legal"));
            if (legal.Length > 0)
            {
                text.Append("\nYour move: ").Append(string.Join(", ", legal)).Append(" (!arcade holdem raise <to>).");
            }

            var last = view != null && view.ContainsKey("last") ? view["last"] as Dictionary<string, object> : null;
            if (last != null)
            {
                text.Append("\nLast hand ").Append(Str(last, "number")).Append(':');
                foreach (var item in BankingLane.Items(last, "awards"))
                {
                    var award = item as Dictionary<string, object>;
                    if (award != null && Str(award, "kind") == "pot")
                    {
                        text.Append(' ').Append(Str(award, "steam")).Append(" won ").Append(Str(award, "tokens"));
                        if (Str(award, "hand").Length > 0)
                        {
                            text.Append(" with ").Append(Str(award, "hand"));
                        }

                        text.Append(';');
                    }
                }

                if (Str(last, "rake") != "0")
                {
                    text.Append(" rake ").Append(Str(last, "rake")).Append('.');
                }
            }

            var lastHand = view != null && view.ContainsKey("lastHand") ? view["lastHand"] as Dictionary<string, object> : null;
            if (Str(lastHand, "seed").Length > 0)
            {
                text.Append("\nLast hand ").Append(Str(lastHand, "round")).Append(", seed ").Append(Str(lastHand, "seed")).Append(" (commit ").Append(Str(lastHand, "commit")).Append(").");
            }

            return text.ToString();
        }

        public static string WheelAnswer(Dictionary<string, object> json)
        {
            return Wheel(json != null && json.ContainsKey("view") ? json["view"] as Dictionary<string, object> : null);
        }

        /// <summary>A shared Klang Roulette wheel.</summary>
        public static string Wheel(Dictionary<string, object> view)
        {
            var text = new StringBuilder("Klang Roulette wheel ").Append(Str(view, "wheel")).Append(" (").Append(BankingLane.Items(view, "seats").Count).Append(" seated), spin ").Append(Str(view, "spin"));
            var window = view != null && view.ContainsKey("window") ? view["window"] as Dictionary<string, object> : null;
            if (window != null)
            {
                text.Append(": betting open, ").Append(BankingLane.Items(window, "bettors").Count).Append(" bet so far (commit ").Append(Str(window, "commit")).Append(").");
            }
            else
            {
                text.Append(": place bets to open the betting window.");
            }

            var last = view != null && view.ContainsKey("last") ? view["last"] as Dictionary<string, object> : null;
            if (last != null)
            {
                text.Append("\nLast spin ").Append(Str(last, "spin")).Append(": ").Append(Str(last, "pocket")).Append(' ').Append(Str(last, "colour")).Append('.');
                foreach (var item in BankingLane.Items(last, "paid"))
                {
                    var paid = item as Dictionary<string, object>;
                    if (paid != null)
                    {
                        text.Append(' ').Append(Str(paid, "steam")).Append(' ').Append(Str(paid, "payout")).Append(" of ").Append(Str(paid, "stake")).Append(';');
                    }
                }

                text.Append(" Seed ").Append(Str(last, "seed")).Append('.');
            }

            return text.Append("\n!arcade wheel bet <bet> <tokens> [...], then !arcade wheel spin.").ToString();
        }

        public static string DiceTableAnswer(Dictionary<string, object> json)
        {
            return DiceTable(json != null && json.ContainsKey("view") ? json["view"] as Dictionary<string, object> : null);
        }

        /// <summary>A 10,000 dice pot table.</summary>
        public static string DiceTable(Dictionary<string, object> view)
        {
            var text = new StringBuilder("10,000 dice table ").Append(Str(view, "table")).Append(" (entry ").Append(Str(view, "entry")).Append(", pot ").Append(Str(view, "pot")).Append(')');
            var result = view != null && view.ContainsKey("result") ? view["result"] as Dictionary<string, object> : null;
            var game = view != null && view.ContainsKey("game") ? view["game"] as Dictionary<string, object> : null;
            if (result != null)
            {
                text.Append(": over.");
                foreach (var item in BankingLane.Items(result, "paid"))
                {
                    var paid = item as Dictionary<string, object>;
                    if (paid != null)
                    {
                        text.Append(' ').Append(Str(paid, "steam")).Append(" won ").Append(Str(paid, "tokens")).Append(';');
                    }
                }

                return text.ToString();
            }

            if (game == null)
            {
                return text.Append(": waiting for ").Append(Str(view, "seats")).Append(" players (").Append(BankingLane.Items(view, "players").Count).Append(" seated).").ToString();
            }

            text.Append(", round ").Append(Str(game, "round")).Append(IsTrue(game, "finalRound") ? " (last round)" : string.Empty).Append(':');
            var current = Str(game, "current");
            foreach (var item in BankingLane.Items(game, "players"))
            {
                var player = item as Dictionary<string, object>;
                if (player != null)
                {
                    text.Append("\n").Append(Str(player, "seat")).Append(": ").Append(Str(player, "steam")).Append(' ').Append(Str(player, "banked"));
                    if (!IsTrue(player, "active")) text.Append(" (left)");
                    if (Str(player, "seat") == current) text.Append(" <- to roll");
                }
            }

            text.Append("\nThis turn ").Append(Str(game, "turnPoints")).Append(", roll: ").Append(string.Join(" ", Texts(BankingLane.Items(game, "roll"))))
                .Append(". !arcade dicetable roll <dice> or !arcade dicetable bank [dice].");
            return text.ToString();
        }

        private static bool IsTrue(Dictionary<string, object> json, string key)
        {
            return json != null && json.ContainsKey(key) && json[key] is bool && (bool)json[key];
        }

        private static string[] Texts(System.Collections.IList items)
        {
            var texts = new string[items.Count];
            for (var i = 0; i < items.Count; i++)
            {
                texts[i] = Convert.ToString(items[i], CultureInfo.InvariantCulture);
            }

            return texts;
        }

        /// <summary>A fixed-point multiplier (a million is 1x) as "1.94", or "-" when absent.</summary>
        private static string Times(Dictionary<string, object> json, string key)
        {
            if (json == null || !json.ContainsKey(key) || json[key] == null)
            {
                return "-";
            }

            var ppm = Convert.ToDouble(json[key], CultureInfo.InvariantCulture);
            return (ppm / 1000000.0).ToString("0.00", CultureInfo.InvariantCulture);
        }

        private static void AppendReveal(StringBuilder text, Dictionary<string, object> json, Dictionary<string, object> settled)
        {
            if (Str(settled, "seed").Length > 0)
            {
                text.Append("\nRound ").Append(Str(json, "round")).Append(", seed ").Append(Str(settled, "seed")).Append(" (commit ").Append(Str(json, "commit")).Append(").");
            }
        }

        public static string Result(string code)
        {
            switch (code)
            {
                case "blackjack": return "Blackjack! Pays 3 to 2.";
                case "push-blackjacks": return "Both blackjack: push.";
                case "bust": return "Bust: you lose.";
                case "dealer-bust": return "Dealer busts: you win.";
                case "win": return "You win.";
                case "lose": return "Dealer wins.";
                case "push": return "Push: your stake back.";
                default: return code;
            }
        }

        /// <summary>A replayed run's result (A3: flagged runs wait for the owner).</summary>
        public static string RunResult(string title, Dictionary<string, object> json)
        {
            var state = Str(json, "state");
            if (state != "verified")
            {
                return title + ": the run was not counted (" + Str(json, "reason") + ").";
            }

            var counted = !json.ContainsKey("counted") || json["counted"] == null || Convert.ToBoolean(json["counted"], CultureInfo.InvariantCulture);
            if (!counted)
            {
                return title + ": " + Str(json, "score") + " points. The run was flagged (" + Join(json["flags"]).Replace(' ', ',')
                    + ") and counts on the board once the owner has looked at it.";
            }

            return title + ": " + Str(json, "score") + " points (best " + Str(json, "best") + ").";
        }

        public static string Hanoi(Dictionary<string, object> json)
        {
            var text = new StringBuilder("Tower of Hanoi (").Append(Str(json, "disks")).Append(" disks), ")
                .Append(Str(json, "moves")).Append(" moves (best possible ").Append(Str(json, "bestMoves")).Append("):\n")
                .Append(Str(json, "text"));
            if (Str(json, "state") == "won")
            {
                text.Append("\nSolved! Score ").Append(Str(json, "score")).Append(" (best ").Append(Str(json, "best")).Append(").");
                AppendFlagged(text, json);
            }
            else
            {
                text.Append("\nMove the top disk with !arcade hanoi <from> <to>, for example !arcade hanoi 1 3.");
            }

            return text.ToString();
        }

        public static string Mines(Dictionary<string, object> json)
        {
            var text = new StringBuilder("Mine Sweep (").Append(Str(json, "level")).Append(", ").Append(Str(json, "mines")).Append(" mines, ")
                .Append(Str(json, "flagged")).Append(" flagged):\n").Append(Str(json, "text"));
            switch (Str(json, "state"))
            {
                case "won":
                    text.Append("\nCleared in ").Append(Str(json, "seconds")).Append(" s! Score ").Append(Str(json, "score"))
                        .Append(" (best ").Append(Str(json, "best")).Append(").");
                    AppendFlagged(text, json);
                    break;
                case "lost":
                    text.Append("\nBoom. Seed ").Append(Str(json, "seed")).Append(" (commit ").Append(Str(json, "commit")).Append(").");
                    break;
                default:
                    text.Append("\n!arcade mines open <cell> or !arcade mines flag <cell>, for example !arcade mines open E5.");
                    break;
            }

            return text.ToString();
        }

        private static void AppendFlagged(StringBuilder text, Dictionary<string, object> json)
        {
            var counted = !json.ContainsKey("counted") || json["counted"] == null || Convert.ToBoolean(json["counted"], CultureInfo.InvariantCulture);
            if (!counted)
            {
                text.Append(" It was played faster than a person can, so it counts on the board once the owner has looked at it.");
            }
        }

        /// <summary>This week's boards: one board's rows, or the top of each with the player's place.</summary>
        public static string Boards(Dictionary<string, object> json, string only)
        {
            var text = new StringBuilder("Weekly boards, week of ").Append(Str(json, "weekOf")).Append(" (").Append(Str(json, "endsInHours")).Append(" h left)")
                .Append(PrizesLine(json).Replace("\n", ". ")).Append(':');
            var any = false;
            foreach (var item in BankingLane.Items(json, "boards"))
            {
                var board = item as Dictionary<string, object>;
                if (board == null || (only != null && Str(board, "board") != only))
                {
                    continue;
                }

                any = true;
                text.Append("\n").Append(Str(board, "title")).Append(':');
                var rows = BankingLane.Items(board, "rows");
                if (rows.Count == 0)
                {
                    text.Append(" no scores yet");
                }

                foreach (var row in rows)
                {
                    var line = row as Dictionary<string, object>;
                    if (line != null)
                    {
                        text.Append(' ').Append(Str(line, "place")).Append(". ").Append(Str(line, "steam")).Append(' ').Append(Str(line, "score")).Append(';');
                    }
                }

                var you = board.ContainsKey("you") ? board["you"] as Dictionary<string, object> : null;
                if (you != null)
                {
                    text.Append(" You: ").Append(Str(you, "place")).Append(" (").Append(Str(you, "score")).Append(").");
                }

                var prizes = BankingLane.Items(board, "prizes");
                // L9-13 note: a board the owner switched off this week shows no amounts.
                object pays;
                if (prizes.Count > 0 && board.TryGetValue("paysThisWeek", out pays) && pays is bool && !(bool)pays)
                {
                    text.Append(" No prizes on this board this week.");
                }
                else if (prizes.Count > 0)
                {
                    text.Append(" Prizes:");
                    foreach (var prize in prizes)
                    {
                        var p = prize as Dictionary<string, object>;
                        if (p != null)
                        {
                            text.Append(' ').Append(Str(p, "place")).Append(": ").Append(Str(p, "tokens"));
                        }
                    }

                    text.Append(" free tokens.");
                }
            }

            if (!any)
            {
                text.Append("\nNo such board. Boards: snake, tower_drop, uranium_rush, hanoi, mines, casino.");
            }

            return text.ToString();
        }
        public static string RoomOf(Dictionary<string, object> json)
        {
            var room = json != null && json.ContainsKey("room") ? json["room"] as Dictionary<string, object> : null;
            return room == null ? "No game." : Room(room);
        }

        /// <summary>A chess room: the board, whose move, the result.</summary>
        public static string Room(Dictionary<string, object> room)
        {
            var text = new StringBuilder("Klang Chess ").Append(Str(room, "room"));
            var state = Str(room, "state");
            if (state == "waiting")
            {
                return text.Append(": waiting for ").Append(Str(room, "invited")).Append(" to join (!arcade chess join ").Append(Str(room, "room")).Append(").").ToString();
            }

            if (Str(room, "aiLevel").Length > 0)
            {
                text.Append(" vs the computer (").Append(Str(room, "aiLevel")).Append(")");
            }
            else if (Str(room, "stake") != "0" && Str(room, "stake").Length > 0)
            {
                text.Append(", ").Append(Str(room, "stake")).Append(" bought tokens each");
            }

            text.Append("\n").Append(Str(room, "board"));
            if (state == "over")
            {
                text.Append("\nGame over: ").Append(Str(room, "result"));
            }
            else if (room.ContainsKey("yourTurn") && Convert.ToBoolean(room["yourTurn"], CultureInfo.InvariantCulture))
            {
                text.Append("\nYour move, for example !arcade move e2e4");
            }

            return text.ToString();
        }

        public static string Rooms(IList rooms, Dictionary<string, object> rating)
        {
            var text = new StringBuilder("Your chess games");
            if (rating != null)
            {
                text.Append(" (rating ").Append(Str(rating, "elo")).Append(", ").Append(Str(rating, "games")).Append(" rated games)");
            }

            text.Append(":");
            var any = false;
            foreach (var item in rooms)
            {
                var room = item as Dictionary<string, object>;
                if (room == null)
                {
                    continue;
                }

                any = true;
                text.Append("\n").Append(Str(room, "room")).Append(": ").Append(Str(room, "state"));
                if (Str(room, "state") == "over")
                {
                    text.Append(", ").Append(Str(room, "result"));
                }
                else if (room.ContainsKey("yourTurn") && Convert.ToBoolean(room["yourTurn"], CultureInfo.InvariantCulture))
                {
                    text.Append(", your move");
                }
            }

            return any ? text.ToString() : text.Append(" none yet. Start one with !arcade chess ai easy").ToString();
        }

        public static string LimitsOf(Dictionary<string, object> json)
        {
            var limits = json != null && json.ContainsKey("limits") ? json["limits"] as Dictionary<string, object> : null;
            var text = new StringBuilder("Your arcade limits: ");
            text.Append(Str(limits, "lossLimit").Length == 0 ? "no daily loss limit" : "daily loss limit " + Str(limits, "lossLimit") + " tokens");
            text.Append(" (lost today: ").Append(Str(limits, "lostToday")).Append(").");
            if (Str(limits, "pendingFromUnixMs").Length > 0)
            {
                text.Append(Str(limits, "pendingClear") == "True" ? " Removing the limit" : " Raising it to " + Str(limits, "pendingLimit"))
                    .Append(" takes effect 24 h after you asked.");
            }

            if (Str(limits, "excludedForever") == "True")
            {
                text.Append(" You have excluded yourself from games with a stake for good.");
            }
            else if (Str(limits, "excludedUntilUnixMs").Length > 0)
            {
                var until = new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc).AddMilliseconds(Convert.ToDouble(limits["excludedUntilUnixMs"], CultureInfo.InvariantCulture));
                text.Append(" You have excluded yourself from games with a stake until ").Append(until.ToString("yyyy-MM-dd HH:mm", CultureInfo.InvariantCulture)).Append(" UTC.");
            }

            return text.ToString();
        }
    }
}

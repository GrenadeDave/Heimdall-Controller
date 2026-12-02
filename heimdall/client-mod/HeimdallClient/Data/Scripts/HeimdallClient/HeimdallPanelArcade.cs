using System;
using System.Collections.Generic;

namespace HeimdallClient
{
    /// <summary>
    /// L7-14: the play views of the turn-based arcade games, as buttons that send
    /// L8's own chat commands (games.cmd runs ext.arcade.&lt;name&gt; through
    /// Commands: the same ranks, cooldowns and audit as typing them). Every answer
    /// is L8's plain text; there is no push, so each view has a Refresh button that
    /// sends the game's show form. The commands are L8's (2026-12-01). Engine-free,
    /// C# 5.
    ///
    /// An action's words are the chat arguments, with three placeholders:
    /// {stake} the picked stake, {field} the typed field as one argument, and
    /// {words} the typed field split on spaces.
    /// </summary>
    public sealed class ArcadeAction
    {
        public string Label;
        public string[] Words;
        /// <summary>Ends a hand or a game: drawn in the primary style.</summary>
        public bool Primary;

        public ArcadeAction(string label, params string[] words)
        {
            Label = label;
            Words = words;
        }

        public bool UsesStake
        {
            get { return Array.IndexOf(Words, "{stake}") >= 0; }
        }

        public bool UsesField
        {
            get { return Array.IndexOf(Words, "{field}") >= 0 || Array.IndexOf(Words, "{words}") >= 0; }
        }
    }

    public sealed class ArcadeTable
    {
        public string Id;
        public string Title;
        /// <summary>The show form, sent by Refresh and when the view opens.</summary>
        public string[] Refresh;
        public readonly List<ArcadeAction> Actions = new List<ArcadeAction>();
        /// <summary>Stake presets in chips (empty: the game takes no stake).</summary>
        public long[] Stakes = new long[0];
        /// <summary>What the typed field is for, or null when the view has none.</summary>
        public string FieldLabel;
        /// <summary>A line of help under the buttons (the clock, the cell format).</summary>
        public string Help = string.Empty;
    }

    public static class ArcadeTables
    {
        public const int MaxField = 64;
        private static readonly long[] Bets = { 10, 50, 100, 500 };

        /// <summary>The play view for a game id, or null (the page then shows L8's play hint).</summary>
        public static ArcadeTable Find(string id)
        {
            switch (id)
            {
                case "blackjack":
                    return Table(id, "Blackjack", new[] { "blackjack" }, Bets, null, "Your turn has a 60 s clock; when it runs out you stand.",
                        new ArcadeAction("Deal", "blackjack", "{stake}"), new ArcadeAction("Hit", "hit"), new ArcadeAction("Stand", "stand") { Primary = true });
                case "hanoi":
                    return Table(id, "Tower of Hanoi", new[] { "hanoi" }, new long[0], null, "Move the whole tower to another peg, one disc at a time.",
                        new ArcadeAction("New game", "hanoi", "new"),
                        new ArcadeAction("1 > 2", "hanoi", "1", "2"), new ArcadeAction("1 > 3", "hanoi", "1", "3"), new ArcadeAction("2 > 1", "hanoi", "2", "1"),
                        new ArcadeAction("2 > 3", "hanoi", "2", "3"), new ArcadeAction("3 > 1", "hanoi", "3", "1"), new ArcadeAction("3 > 2", "hanoi", "3", "2"));
                case "mines":
                    return Table(id, "Mine Sweep", new[] { "mines" }, new long[0], "Cell (for example E5)", "Type a cell, then Open or Flag.",
                        new ArcadeAction("New: easy", "mines", "new", "easy"), new ArcadeAction("New: medium", "mines", "new", "medium"),
                        new ArcadeAction("New: hard", "mines", "new", "hard"), new ArcadeAction("Open", "mines", "open", "{field}") { Primary = true },
                        new ArcadeAction("Flag", "mines", "flag", "{field}"));
                case "chess":
                    return Table(id, "Klang Chess", new[] { "chess", "board" }, new long[0], "Move (e2e4) or game", "60 s per move; two missed moves forfeit the game.",
                        new ArcadeAction("Play AI: easy", "chess", "ai", "easy"), new ArcadeAction("Play AI: medium", "chess", "ai", "medium"),
                        new ArcadeAction("Play AI: hard", "chess", "ai", "hard"), new ArcadeAction("My games", "chess", "list"),
                        new ArcadeAction("Join game", "chess", "join", "{field}"), new ArcadeAction("Move", "move", "{field}") { Primary = true },
                        new ArcadeAction("Resign", "resign"));
                case "roulette":
                    // L8's roulette is one game: a single spin, or a shared wheel (no game id of its own).
                    return Table(id, "Roulette", new[] { "wheel" }, Bets, "Bets (red 10 17 5), or a wheel to join",
                        "Single spin: up to 8 bets (0-36, red, black, odd, even, low, high, dozen1-3, column1-3). Shared wheel: bets stay open 30 s; it spins when everyone is ready.",
                        new ArcadeAction("Red", "roulette", "red", "{stake}"), new ArcadeAction("Black", "roulette", "black", "{stake}"),
                        new ArcadeAction("Odd", "roulette", "odd", "{stake}"), new ArcadeAction("Even", "roulette", "even", "{stake}"),
                        new ArcadeAction("Spin my bets", "roulette", "{words}") { Primary = true },
                        new ArcadeAction("Wheels", "wheel", "wheels"), new ArcadeAction("Open a wheel", "wheel", "open"), new ArcadeAction("Join wheel", "wheel", "join", "{field}"),
                        new ArcadeAction("Wheel: red", "wheel", "bet", "red", "{stake}"), new ArcadeAction("Wheel: black", "wheel", "bet", "black", "{stake}"),
                        new ArcadeAction("Ready", "wheel", "spin"), new ArcadeAction("Leave wheel", "wheel", "leave"));
                case "wheel":
                    return Table(id, "Roulette wheel", new[] { "wheel" }, Bets, "Wheel to join", "Betting stays open 30 s after the first bet; the wheel spins when everyone is ready.",
                        new ArcadeAction("Wheels", "wheel", "wheels"), new ArcadeAction("Open a wheel", "wheel", "open"), new ArcadeAction("Join", "wheel", "join", "{field}"),
                        new ArcadeAction("Bet red", "wheel", "bet", "red", "{stake}"), new ArcadeAction("Bet black", "wheel", "bet", "black", "{stake}"),
                        new ArcadeAction("Ready", "wheel", "spin") { Primary = true }, new ArcadeAction("Leave", "wheel", "leave"));
                case "ore_reels":
                case "reels":
                    return Table(id, "Ore Reels", null, Bets, null, "One spin per press.",
                        new ArcadeAction("Spin", "reels", "{stake}") { Primary = true });
                case "hilo":
                    return Table(id, "Hi-Lo", new[] { "hilo" }, Bets, null, "60 s per call; when it runs out you cash out. Cash out after your first call.",
                        new ArcadeAction("Deal", "hilo", "{stake}"), new ArcadeAction("Higher", "hilo", "higher"), new ArcadeAction("Lower", "hilo", "lower"),
                        new ArcadeAction("Cash out", "hilo", "cash") { Primary = true });
                case "dice":
                    return Table(id, "10,000 dice", new[] { "dice" }, Bets, "Dice to set aside (for example 155)", "120 s per turn; when it runs out the house plays it out.",
                        new ArcadeAction("Start", "dice", "{stake}"), new ArcadeAction("Roll", "dice", "roll", "{field}") { Primary = true },
                        new ArcadeAction("Bank", "dice", "bank"));
                case "dice_table":
                case "dicetable":
                    return Table(id, "10,000 dice table", new[] { "dicetable" }, Bets, "Table, or dice to set aside", "60 s per turn.",
                        new ArcadeAction("Tables", "dicetable", "tables"), new ArcadeAction("Open a table", "dicetable", "open", "{stake}"),
                        new ArcadeAction("Join", "dicetable", "join", "{field}"), new ArcadeAction("Roll", "dicetable", "roll", "{field}") { Primary = true },
                        new ArcadeAction("Bank", "dicetable", "bank"), new ArcadeAction("Leave", "dicetable", "leave"));
                case "holdem":
                    return Table(id, "Hold'em", new[] { "holdem" }, Bets, "Table and buy-in, or raise to", "30 s per turn; when it runs out you check or fold.",
                        new ArcadeAction("Tables", "holdem", "tables"), new ArcadeAction("Join", "holdem", "join", "{words}"),
                        new ArcadeAction("Fold", "holdem", "fold"), new ArcadeAction("Check", "holdem", "check"), new ArcadeAction("Call", "holdem", "call"),
                        new ArcadeAction("Raise to", "holdem", "raise", "{field}") { Primary = true }, new ArcadeAction("All in", "holdem", "allin"),
                        new ArcadeAction("Leave", "holdem", "leave"));
                default:
                    return null;
            }
        }

        /// <summary>Real-time games played on the panel's own screen (L7-14 part 2).</summary>
        public static bool RealTime(string id)
        {
            return id == "snake" || id == "tower_drop" || id == "uranium_rush";
        }

        /// <summary>
        /// The games.cmd arguments for an action: its words with the placeholders filled. Null and a
        /// plain-words error when something is missing (no stake picked, an empty or unusable field).
        /// </summary>
        public static string[] Build(ArcadeAction action, long stake, string field, out string error)
        {
            error = null;
            field = (field ?? string.Empty).Trim();
            var words = new List<string>();
            foreach (var word in action.Words)
            {
                if (word == "{stake}")
                {
                    if (stake <= 0)
                    {
                        error = "Pick a stake first.";
                        return null;
                    }

                    words.Add(stake.ToString(System.Globalization.CultureInfo.InvariantCulture));
                }
                else if (word == "{field}" || word == "{words}")
                {
                    if (field.Length == 0)
                    {
                        error = "Type it in the box first.";
                        return null;
                    }

                    if (!PanelTextField.AllowedText(field) || field.Length > MaxField)
                    {
                        error = "That can't be sent: no quotes or backslashes, at most " + MaxField + " characters.";
                        return null;
                    }

                    if (word == "{field}")
                    {
                        if (field.IndexOf(' ') >= 0)
                        {
                            error = "Type one word, without spaces.";
                            return null;
                        }

                        words.Add(field);
                    }
                    else
                    {
                        foreach (var part in field.Split(' '))
                        {
                            if (part.Length > 0)
                            {
                                words.Add(part);
                            }
                        }
                    }
                }
                else
                {
                    words.Add(word);
                }
            }

            // The wire takes 16 request arguments.
            if (words.Count > HeimdallPanelMessage.MaxRequestArgs)
            {
                error = "Too many words for one command.";
                return null;
            }

            return words.ToArray();
        }

        /// <summary>The chat line the same action would be ("!arcade hit"), for the view's help.</summary>
        public static string ChatLine(string[] words)
        {
            return "!arcade " + string.Join(" ", words);
        }

        private static ArcadeTable Table(string id, string title, string[] refresh, long[] stakes, string field, string help, params ArcadeAction[] actions)
        {
            var table = new ArcadeTable { Id = id, Title = title, Refresh = refresh, Stakes = stakes, FieldLabel = field, Help = help };
            table.Actions.AddRange(actions);
            return table;
        }
    }
}

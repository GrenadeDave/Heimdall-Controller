using System;
using System.Collections.Generic;
using Sandbox.ModAPI;
using VRage.Input;
using VRageMath;

namespace HeimdallClient
{
    /// <summary>
    /// L7-14: the Games page lists every game, a page at a time, and an open game
    /// has a Play button. The turn-based games open a play view, with buttons
    /// that send L8's own chat commands and L8's answers shown below. The
    /// real-time games (Snake, Tower Drop, Uranium Rush) play on the panel's own
    /// screen (part 2). A game the panel has no view for shows L8's chat usage.
    /// </summary>
    public partial class HeimdallPanelScreen
    {
        private const int GamesPerPage = 6;
        private const int GameLogLines = 9;

        private int _gamesPage;
        private string _gameView;
        private string _gameTitle = string.Empty;
        private string _gamePlay = string.Empty;
        private ArcadeTable _gameTable;
        private long _gameStake;
        private PanelTextField _gameField;
        private bool _gameFocus;
        private readonly List<string> _gameLog = new List<string>();
        private readonly KeyRepeat _gameBackspace = new KeyRepeat();

        // ---- answers ----------------------------------------------------------

        /// <summary>A play view's answer; true when it was handled here.</summary>
        private bool DeliverGame(PanelResponse response)
        {
            if (DeliverRun(response))
            {
                return true;
            }

            if (response.Op != HeimdallPanelMessage.OpGamesCmd)
            {
                return false;
            }

            var ok = response.Status == HeimdallPanelMessage.StatusOk;
            var meta = HeimdallPanelMessage.ParseMeta(response.Meta);
            string seconds;
            var text = response.Text.Length > 0 ? response.Text
                : response.Status == "cooldown" && meta.TryGetValue("cooldownSeconds", out seconds) && seconds.Length > 0 ? "On cooldown: try again in " + seconds + " s."
                : Plain(response.Status);
            AddGameLog(text);
            SetStatus(ok ? string.Empty : FirstLine(text), ok ? Muted : response.Status == "denied" ? Bad : Warn);
            return true;
        }

        private void AddGameLog(string text)
        {
            if (string.IsNullOrEmpty(text))
            {
                return;
            }

            // Newest last; L8's answers may hold several lines (a board, a hand).
            foreach (var line in (text ?? string.Empty).Replace("\r", string.Empty).Split('\n'))
            {
                _gameLog.Add(line);
            }

            if (_gameLog.Count > 60)
            {
                _gameLog.RemoveRange(0, _gameLog.Count - 60);
            }
        }

        private static string FirstLine(string text)
        {
            var cut = (text ?? string.Empty).IndexOf('\n');
            return cut < 0 ? text ?? string.Empty : text.Substring(0, cut);
        }

        // ---- clicks -------------------------------------------------------------

        private bool GameClick(Button button)
        {
            switch (button.Op)
            {
                case "games-page":
                    _gamesPage = Math.Max(0, _gamesPage + (button.Arg == "next" ? 1 : -1));
                    return true;
                case "game-open":
                    OpenGame(button.Arg, button.Name, button.Arg2);
                    return true;
                case "game-back":
                    CloseGame();
                    return true;
                case "run-start":
                    StartRun();
                    return true;
                case "game-stake":
                    long.TryParse(button.Arg, out _gameStake);
                    return true;
                case "game-focus":
                    _gameFocus = true;
                    return true;
                case "game-refresh":
                    if (_gameTable != null && _gameTable.Refresh != null)
                    {
                        SendGame(_gameTable.Refresh);
                    }

                    return true;
                case "game-act":
                    int index;
                    if (_gameTable != null && int.TryParse(button.Arg, out index) && index >= 0 && index < _gameTable.Actions.Count)
                    {
                        Act(_gameTable.Actions[index]);
                    }

                    return true;
                default:
                    return false;
            }
        }

        private void OpenGame(string id, string title, string play)
        {
            CloseGame();
            _gameView = id;
            _gameTitle = title ?? id;
            _gamePlay = play ?? string.Empty;
            _gameTable = ArcadeTables.Find(id);
            _gameField = _gameTable != null && _gameTable.FieldLabel != null ? new PanelTextField(ArcadeTables.MaxField, false) : null;
            _gameStake = _gameTable != null && _gameTable.Stakes.Length > 0 ? _gameTable.Stakes[0] : 0;
            if (_gameTable != null && _gameTable.Refresh != null)
            {
                // Whatever is already going on at this table.
                SendGame(_gameTable.Refresh);
            }
        }

        private void CloseGame()
        {
            // Leaving a run that is playing sends nothing: it is not scored.
            _run = null;
            _runPhase = RunIdle;
            _runResult = null;
            _runError = string.Empty;
            _gameView = null;
            _gameTable = null;
            _gameField = null;
            _gameFocus = false;
            _gameLog.Clear();
            _gameStake = 0;
        }

        private void Act(ArcadeAction action)
        {
            string error;
            var words = ArcadeTables.Build(action, _gameStake, _gameField != null ? _gameField.Value : null, out error);
            if (words == null)
            {
                SetStatus(error, Warn);
                return;
            }

            SendGame(words);
            if (action.UsesField && _gameField != null)
            {
                _gameField.Set(string.Empty);
            }
        }

        private void SendGame(string[] words)
        {
            if (!_session.Send(HeimdallPanelMessage.OpGamesCmd, words))
            {
                SetStatus("Still waiting for the server...", Muted);
                return;
            }

            AddGameLog("> " + ArcadeTables.ChatLine(words));
        }

        // ---- keys ------------------------------------------------------------------

        /// <summary>Typing in a play view's box takes the keyboard; true when this frame's keys were used here.</summary>
        private bool GameInput(VRage.ModAPI.IMyInput input)
        {
            if (RunInput(input))
            {
                return true;
            }

            if (_gameView == null || _page != PageGames || _gameField == null || !_gameFocus)
            {
                return false;
            }

            if (TypingWorks)
            {
                _gameField.Feed(input.TextInput);
                if (_gameBackspace.Step(input.IsKeyPress(MyKeys.Back), (long)(DateTime.UtcNow - DateTime.MinValue).TotalMilliseconds))
                {
                    _gameField.Backspace();
                }
            }

            if (input.IsNewKeyPressed(MyKeys.Enter) && _gameTable != null)
            {
                // Enter: the view's main action that uses the box (Open, Move, Roll...).
                foreach (var action in _gameTable.Actions)
                {
                    if (action.UsesField && action.Primary)
                    {
                        Act(action);
                        break;
                    }
                }
            }

            return true;
        }

        /// <summary>Esc: leave the box, then the play view. True when it was used here.</summary>
        private bool GameCancel()
        {
            if (_page != PageGames || _gameView == null)
            {
                return false;
            }

            if (_gameFocus)
            {
                _gameFocus = false;
                return true;
            }

            if (_runPhase == RunPlaying)
            {
                AbandonRun();
                return true;
            }

            CloseGame();
            return true;
        }

        // ---- drawing ---------------------------------------------------------------

        /// <summary>The games list, a page at a time, with a Play button on each open game.</summary>
        private float DrawGamesList(float x, float y, float width)
        {
            var games = new List<int>();
            var plays = new Dictionary<string, string>();
            for (var row = 0; row < _games.Rows; row++)
            {
                if (_games.Cell(row, 0) == "game")
                {
                    games.Add(row);
                }
                else if (_games.Cell(row, 0) == "play")
                {
                    plays[_games.Cell(row, 1)] = _games.Cell(row, 2);
                }
            }

            var pages = Math.Max(1, (games.Count + GamesPerPage - 1) / GamesPerPage);
            _gamesPage = Math.Min(_gamesPage, pages - 1);
            for (var i = _gamesPage * GamesPerPage; i < games.Count && i < (_gamesPage + 1) * GamesPerPage; i++)
            {
                var row = games[i];
                Rect(x, y, width, RowHeight - 0.004f, (i & 1) == 0 ? Surface : Back);
                var title = _games.Cell(row, 2);
                Label(title, x + 0.006f, y + 0.007f, 0.64f, TextColor, false, width * 0.34f - 0.012f);
                var kind = _games.Cell(row, 3);
                var bar = kind.IndexOf('|');
                Label(bar < 0 ? kind : kind.Substring(0, bar), x + width * 0.34f, y + 0.007f, 0.6f, Muted, false, width * 0.16f - 0.006f);
                var players = bar < 0 ? string.Empty : kind.Substring(bar + 1);
                Label(players.Length == 0 ? string.Empty : players + (players == "1" ? " player" : " players"), x + width * 0.5f, y + 0.007f, 0.6f, Muted, false, width * 0.16f - 0.006f);
                var state = _games.Cell(row, 4);
                // L8-A2: "closed" until the owner approves the game for this server.
                Label(state == "open" ? "Open" : state == "closed" ? "Not open here yet" : "Coming soon", x + width * 0.66f, y + 0.007f, 0.6f, state == "open" ? Good : Muted, false, width * 0.2f - 0.006f);
                if (state == "open")
                {
                    string play;
                    plays.TryGetValue(_games.Cell(row, 1), out play);
                    var button = AddButton("Play", x + width - 0.075f, y + 0.003f, 0.07f, RowHeight - 0.01f, "game-open", _games.Cell(row, 1), true);
                    button.Name = title;
                    button.Arg2 = play ?? string.Empty;
                }

                y += RowHeight;
            }

            if (games.Count == 0)
            {
                Label("No games are open yet.", x, y + 0.004f, 0.64f, Muted);
                y += RowHeight;
            }
            else if (pages > 1)
            {
                AddButton("< Prev", x, y + 0.002f, 0.07f, 0.026f, "games-page", "prev", false);
                Label("Page " + (_gamesPage + 1) + " of " + pages + " (" + games.Count + " games)", x + 0.08f, y + 0.005f, 0.6f, Muted);
                AddButton("Next >", x + width * 0.4f, y + 0.002f, 0.07f, 0.026f, "games-page", "next", false);
                y += 0.032f;
            }

            return y;
        }

        private void DrawGameView(float x, float y, float width)
        {
            AddButton("< Games", x, y - 0.004f, 0.09f, 0.03f, "game-back", null, false);
            Label(_gameTitle, x + 0.11f, y, 0.8f, TextColor, false, width * 0.5f);
            if (_gameTable != null && _gameTable.Refresh != null)
            {
                AddButton(_session.Waiting(HeimdallPanelMessage.OpGamesCmd) ? "..." : "Refresh", x + width - 0.08f, y - 0.004f, 0.08f, 0.03f, "game-refresh", null, false);
            }

            y += 0.045f;
            if (_gameTable == null)
            {
                if (ArcadeTables.RealTime(_gameView))
                {
                    // L7-14 part 2: the game plays right here.
                    DrawRunView(x, y, width);
                    return;
                }

                DrawPlayCard(x, y, width);
                return;
            }

            if (_gameTable.Stakes.Length > 0)
            {
                Label("STAKE", x, y + 0.006f, 0.55f, Muted);
                var sx = x + 0.07f;
                foreach (var stake in _gameTable.Stakes)
                {
                    AddButton(Chips(stake.ToString(System.Globalization.CultureInfo.InvariantCulture)), sx, y, 0.09f, 0.028f, "game-stake",
                        stake.ToString(System.Globalization.CultureInfo.InvariantCulture), stake == _gameStake);
                    sx += 0.096f;
                }

                y += 0.038f;
            }

            if (_gameField != null)
            {
                Label(_gameTable.FieldLabel.ToUpperInvariant(), x, y, 0.55f, Muted);
                y += 0.022f;
                var focused = _gameFocus;
                var boxWidth = Math.Min(width, 0.3f);
                Rect(x, y, boxWidth, 0.03f, focused ? SurfaceHover : Surface);
                Outline(x, y, boxWidth, 0.03f, focused ? Accent : Border);
                var caret = focused && DateTime.UtcNow.Millisecond < 600;
                var text = _gameField.Value.Length == 0 && !focused ? (TypingWorks ? "Click to type" : "Typing is not available; use chat") : _gameField.Display(caret, 36);
                Label(text, x + 0.005f, y + 0.006f, 0.62f, _gameField.Value.Length == 0 && !focused ? Muted : TextColor, false, boxWidth - 0.01f);
                if (TypingWorks)
                {
                    _buttons.Add(new Button { Min = new Vector2(x, y), Max = new Vector2(x + boxWidth, y + 0.03f), Op = "game-focus" });
                }

                y += 0.038f;
            }

            var bx = x;
            for (var i = 0; i < _gameTable.Actions.Count; i++)
            {
                var action = _gameTable.Actions[i];
                if (bx + ToolWidth > x + width)
                {
                    bx = x;
                    y += 0.036f;
                }

                AddButton(action.Label, bx, y, ToolWidth, 0.03f, "game-act", i.ToString(System.Globalization.CultureInfo.InvariantCulture), action.Primary);
                bx += ToolWidth + ToolGap;
            }

            y += 0.04f;
            if (_gameTable.Help.Length > 0)
            {
                Label(_gameTable.Help, x, y, 0.58f, Muted, false, width);
                y += 0.028f;
            }

            // L8's answers, newest at the bottom.
            Rect(x, y, width, 0.0015f, Border);
            y += 0.01f;
            var bottom = Top + Height - 0.06f;
            var lines = new List<string>();
            foreach (var entry in _gameLog)
            {
                foreach (var line in HeimdallPanelText.Wrap(entry.Length == 0 ? " " : entry, 0.62f, width - 0.01f, 3))
                {
                    lines.Add(line);
                }
            }

            var room = Math.Max(1, (int)((bottom - y) / 0.024f));
            for (var i = Math.Max(0, lines.Count - room); i < lines.Count; i++)
            {
                Label(lines[i], x + 0.005f, y, 0.62f, lines[i].StartsWith("> ", StringComparison.Ordinal) ? Accent : TextColor, false, width - 0.01f);
                y += 0.024f;
            }

            if (_gameLog.Count == 0)
            {
                Label("Pick a button to play. Every move is the same as typing it in chat.", x + 0.005f, y, 0.62f, Muted, false, width);
            }
        }

        /// <summary>A game with no play view yet: how to play it in chat (L8's usage).</summary>
        private void DrawPlayCard(float x, float y, float width)
        {
            if (ArcadeTables.RealTime(_gameView))
            {
                Label("This game plays on its own screen in the panel.", x, y, 0.66f, TextColor, false, width);
                y += 0.032f;
            }

            Label(_gamePlay.Length > 0 ? "In chat:" : "Type !arcade in chat for this game's commands.", x, y, 0.64f, Muted, false, width);
            y += 0.03f;
            if (_gamePlay.Length > 0)
            {
                foreach (var line in HeimdallPanelText.Wrap(_gamePlay, 0.7f, width, 4))
                {
                    Label(line, x, y, 0.7f, Accent, false, width);
                    y += 0.03f;
                }
            }
        }
    }
}

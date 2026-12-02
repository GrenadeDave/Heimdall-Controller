using System;
using System.Collections.Generic;
using HeimdallClient.Arcade;
using Sandbox.ModAPI;
using VRage.Input;
using VRageMath;

namespace HeimdallClient
{
    /// <summary>
    /// L7-14: Snake, Tower Drop and Uranium Rush on the panel's own screen.
    /// Start asks the arcade for a run (a seed). The game is drawn with the
    /// panel's plain shapes, and every input is recorded. At the end the log is
    /// sent in parts, then finished: the Controller replays it, and its score,
    /// best, flags and whether it counted are shown.
    /// </summary>
    public partial class HeimdallPanelScreen
    {
        private const string RunIdle = "idle";
        private const string RunStarting = "starting";
        private const string RunPlaying = "playing";
        private const string RunSending = "sending";
        private const string RunFinishing = "finishing";
        private const string RunDone = "done";

        private string _runPhase = RunIdle;
        private ArcadeRun _run;
        private DateTime _runStartUtc;
        private List<string> _runParts;
        private int _runSent;
        private PanelResponse _runResult;
        private string _runError = string.Empty;
        private int _runClientScore;

        // ---- answers ----------------------------------------------------------

        private bool DeliverRun(PanelResponse response)
        {
            if (response.Op != HeimdallPanelMessage.OpGamesStart && response.Op != HeimdallPanelMessage.OpGamesLog && response.Op != HeimdallPanelMessage.OpGamesFinish)
            {
                return false;
            }

            var ok = response.Status == HeimdallPanelMessage.StatusOk;
            var meta = HeimdallPanelMessage.ParseMeta(response.Meta);
            if (!ok)
            {
                _runPhase = _runPhase == RunStarting ? RunIdle : RunDone;
                _runError = response.Text.Length > 0 ? response.Text : Plain(response.Status);
                SetStatus(_runError, response.Status == "denied" ? Bad : Warn);
                return true;
            }

            switch (response.Op)
            {
                case HeimdallPanelMessage.OpGamesStart:
                    string run, seed, rules, game;
                    meta.TryGetValue("run", out run);
                    meta.TryGetValue("seed", out seed);
                    meta.TryGetValue("rules", out rules);
                    meta.TryGetValue("game", out game);
                    _run = _runPhase == RunStarting && game == _gameView ? ArcadeRun.Start(game, run, seed, rules) : null;
                    if (_run == null)
                    {
                        _runPhase = RunIdle;
                        _runError = "This panel can't play that run (the arcade's rules are newer). Update the mod.";
                        SetStatus(_runError, Warn);
                        return true;
                    }

                    _runPhase = RunPlaying;
                    _runStartUtc = DateTime.UtcNow;
                    SetStatus(string.Empty, Muted);
                    return true;
                case HeimdallPanelMessage.OpGamesLog:
                    SendNextPart();
                    return true;
                default:
                    _runResult = response;
                    _runPhase = RunDone;
                    SetStatus(string.Empty, Muted);
                    return true;
            }
        }

        // ---- the run -------------------------------------------------------------

        private void StartRun()
        {
            if (_runPhase == RunStarting || _runPhase == RunPlaying || _runPhase == RunSending || _runPhase == RunFinishing)
            {
                return;
            }

            _run = null;
            _runResult = null;
            _runError = string.Empty;
            if (_session.Send(HeimdallPanelMessage.OpGamesStart, new[] { _gameView }))
            {
                _runPhase = RunStarting;
                SetStatus("Starting a run...", Muted);
            }
        }

        /// <summary>The run ended: send its log, a part at a time, then finish it.</summary>
        private void EndRun()
        {
            _runClientScore = _run.Score;
            _runParts = ArcadeRun.Chunks(_run.Finish(), ArcadeRun.ChunkChars);
            _runSent = 0;
            _runPhase = RunSending;
            SendNextPart();
        }

        private void SendNextPart()
        {
            if (_run == null || _runParts == null)
            {
                return;
            }

            if (_runSent < _runParts.Count)
            {
                var part = _runSent + 1;
                if (_session.Send(HeimdallPanelMessage.OpGamesLog, new[] { _run.Run, part.ToString(), _runParts.Count.ToString(), _runParts[_runSent] }))
                {
                    _runSent = part;
                }

                return;
            }

            if (_session.Send(HeimdallPanelMessage.OpGamesFinish, new[] { _run.Run }))
            {
                _runPhase = RunFinishing;
            }
        }

        private void AbandonRun()
        {
            _run = null;
            _runPhase = RunIdle;
            _runError = "Run left. It was not sent, so it was not scored.";
        }

        // ---- keys ------------------------------------------------------------------

        /// <summary>While a run plays, the keys and the mouse are the game's. True when used here.</summary>
        private bool RunInput(VRage.ModAPI.IMyInput input)
        {
            if (_gameView == null || _page != PageGames || !ArcadeTables.RealTime(_gameView))
            {
                return false;
            }

            if (_runPhase != RunPlaying || _run == null)
            {
                if ((_runPhase == RunIdle || _runPhase == RunDone) && (input.IsNewKeyPressed(MyKeys.Enter) || input.IsNewKeyPressed(MyKeys.Space)))
                {
                    StartRun();
                    return true;
                }

                return false;
            }

            if (_run.Snake != null)
            {
                if (input.IsNewKeyPressed(MyKeys.Up) || input.IsNewKeyPressed(MyKeys.W)) _run.Turn('U');
                else if (input.IsNewKeyPressed(MyKeys.Down) || input.IsNewKeyPressed(MyKeys.S)) _run.Turn('D');
                else if (input.IsNewKeyPressed(MyKeys.Left) || input.IsNewKeyPressed(MyKeys.A)) _run.Turn('L');
                else if (input.IsNewKeyPressed(MyKeys.Right) || input.IsNewKeyPressed(MyKeys.D)) _run.Turn('R');
            }
            else if (_run.Tower != null)
            {
                if (input.IsNewKeyPressed(MyKeys.Space) || input.IsNewKeyPressed(MyKeys.Enter) || input.IsNewLeftMousePressed())
                {
                    _run.Drop();
                }
            }
            else if (_run.Rush != null)
            {
                // The collector chases the mouse; A and D (or the arrows) push it when the mouse is still.
                Vector2 cursor;
                if (MyScreenSpace.TryGetCursorPosition(out cursor) && _fieldWidth > 0f && cursor.X >= _fieldLeft - 0.05f && cursor.X <= _fieldLeft + _fieldWidth + 0.05f)
                {
                    _run.Chase((cursor.X - _fieldLeft) / _fieldWidth * UraniumRushSim.FieldWidth);
                }
                else if (input.IsKeyPress(MyKeys.A) || input.IsKeyPress(MyKeys.Left))
                {
                    _run.Rush.SetVelocity(-16);
                }
                else if (input.IsKeyPress(MyKeys.D) || input.IsKeyPress(MyKeys.Right))
                {
                    _run.Rush.SetVelocity(16);
                }
            }

            return true;
        }

        // ---- drawing ---------------------------------------------------------------

        private float _fieldLeft;
        private float _fieldWidth;

        private void DrawRunView(float x, float y, float width)
        {
            if (_runPhase == RunPlaying && _run != null)
            {
                _run.Advance((long)(DateTime.UtcNow - _runStartUtc).TotalMilliseconds);
                if (_run.Ended)
                {
                    EndRun();
                }
            }

            var bottom = Top + Height - 0.06f;
            var side = Math.Min(bottom - y, (width * 0.62f) * _aspect);
            var fieldHeight = side;
            switch (_runPhase)
            {
                case RunPlaying:
                case RunSending:
                case RunFinishing:
                    DrawField(x, y, fieldHeight);
                    DrawRunSide(x + _fieldWidth + 0.02f, y, width - _fieldWidth - 0.02f);
                    return;
                default:
                    DrawRunCard(x, y, width);
                    return;
            }
        }

        private void DrawRunCard(float x, float y, float width)
        {
            Label(RunTitle(_gameView), x, y, 0.8f, TextColor, false, width);
            y += 0.04f;
            foreach (var line in RunHelp(_gameView))
            {
                Label(line, x, y, 0.62f, Muted, false, width);
                y += 0.028f;
            }

            y += 0.01f;
            if (_runResult != null)
            {
                var meta = HeimdallPanelMessage.ParseMeta(_runResult.Meta);
                var verified = Value(meta, "state") == "verified";
                Card(x, y, (width - 0.03f) / 3f, "Score", verified ? Value(meta, "score") : "-");
                Card(x + (width - 0.03f) / 3f + 0.015f, y, (width - 0.03f) / 3f, "Your best", Value(meta, "best"));
                Card(x + 2 * ((width - 0.03f) / 3f + 0.015f), y, (width - 0.03f) / 3f, "On the board", Value(meta, "counted") == "1" ? "Counted" : "Not counted");
                y += 0.1f;
                var said = verified ? "The server replayed your run and scored it." : Value(meta, "state") == "preview" ? "Your score here: " + _runClientScore + ". In the preview nothing is sent or scored." : "The server did not accept the run: " + Value(meta, "reason") + ".";
                Label(said, x, y, 0.62f, verified ? Good : Warn, false, width);
                y += 0.028f;
                var flags = ArcadeRun.FlagWords(Value(meta, "flags") == "-" ? string.Empty : Value(meta, "flags"));
                if (flags.Length > 0)
                {
                    Label(flags, x, y, 0.6f, Warn, false, width);
                    y += 0.028f;
                }

                if (_runResult.Text.Length > 0)
                {
                    Label(_runResult.Text, x, y, 0.6f, Muted, false, width);
                    y += 0.028f;
                }
            }
            else if (_runError.Length > 0)
            {
                Label(_runError, x, y, 0.62f, Warn, false, width);
                y += 0.03f;
            }

            y += 0.01f;
            AddButton(_runPhase == RunStarting ? "Starting..." : _runResult != null ? "Play again" : "Start", x, y, 0.14f, 0.036f, "run-start", null, true);
            Label("Enter or Space: start", x + 0.155f, y + 0.009f, 0.58f, Muted);
        }

        private void DrawRunSide(float x, float y, float width)
        {
            Label(RunTitle(_gameView), x, y, 0.72f, TextColor, false, width);
            y += 0.036f;
            Label("Score (yours): " + (_run != null ? _run.Score : _runClientScore), x, y, 0.66f, Accent, false, width);
            y += 0.03f;
            if (_run != null)
            {
                var seconds = _run.TickCount / 60;
                Label("Time: " + seconds / 60 + ":" + (seconds % 60).ToString("00"), x, y, 0.62f, Muted, false, width);
                y += 0.03f;
            }

            if (_runPhase == RunSending)
            {
                Label("Sending the run: " + _runSent + " of " + (_runParts != null ? _runParts.Count : 0), x, y, 0.62f, Warn, false, width);
                y += 0.03f;
            }
            else if (_runPhase == RunFinishing)
            {
                Label("The server is replaying your run...", x, y, 0.62f, Warn, false, width);
                y += 0.03f;
            }

            y += 0.01f;
            foreach (var line in RunHelp(_gameView))
            {
                foreach (var wrapped in HeimdallPanelText.Wrap(line, 0.58f, width, 2))
                {
                    Label(wrapped, x, y, 0.58f, Muted, false, width);
                    y += 0.024f;
                }
            }

            Label("Esc: leave the run (not scored)", x, y + 0.01f, 0.58f, Muted, false, width);
        }

        /// <summary>The game board, drawn with the panel's own square sprite (original art: flat cells and bars).</summary>
        private void DrawField(float x, float y, float height)
        {
            var w = height / _aspect;
            _fieldLeft = x;
            _fieldWidth = w;
            Rect(x, y, w, height, new Color(4, 12, 20, 255));
            Outline(x, y, w, height, Border);
            if (_run == null)
            {
                return;
            }

            if (_run.Snake != null)
            {
                var sim = _run.Snake.Sim;
                var cw = w / SnakeSim.Width;
                var ch = height / SnakeSim.Height;
                if (sim.FoodX >= 0)
                {
                    Rect(x + sim.FoodX * cw + cw * 0.2f, y + sim.FoodY * ch + ch * 0.2f, cw * 0.6f, ch * 0.6f, Warn);
                }

                for (var i = sim.Length - 1; i >= 0; i--)
                {
                    Rect(x + sim.BodyX(i) * cw + cw * 0.06f, y + sim.BodyY(i) * ch + ch * 0.06f, cw * 0.88f, ch * 0.88f, i == 0 ? (sim.Dead ? Bad : Good) : Accent);
                }
            }
            else if (_run.Tower != null)
            {
                var sim = _run.Tower.Sim;
                var cw = w / TowerDropSim.Width;
                var ch = height / TowerDropSim.Height;
                for (var cy = 0; cy < TowerDropSim.Height; cy++)
                {
                    for (var cx = 0; cx < TowerDropSim.Width; cx++)
                    {
                        if (sim.IsLanded(cx, cy))
                        {
                            // Row 0 at the bottom.
                            Rect(x + cx * cw + cw * 0.05f, y + height - (cy + 1) * ch + ch * 0.05f, cw * 0.9f, ch * 0.9f, Border);
                        }
                    }
                }

                if (!sim.Ended)
                {
                    for (var cx = sim.X; cx < sim.X + sim.RowWidth && cx < TowerDropSim.Width; cx++)
                    {
                        Rect(x + cx * cw + cw * 0.05f, y + height - (sim.Row + 1) * ch + ch * 0.05f, cw * 0.9f, ch * 0.9f, Accent);
                    }
                }
            }
            else if (_run.Rush != null)
            {
                var sim = _run.Rush.Sim;
                var sx = w / UraniumRushSim.FieldWidth;
                var sy = height / UraniumRushSim.FieldHeight;
                for (var i = 0; i < sim.ItemCount; i++)
                {
                    var item = sim.ItemAt(i);
                    var px = item.X16 / 16f;
                    var py = item.Y16 / 16f;
                    if (py < 0 || py > UraniumRushSim.FieldHeight)
                    {
                        continue;
                    }

                    var color = item.Kind == RushItemKind.Uranium ? Good : item.Kind == RushItemKind.Battery ? Warn : Muted;
                    Rect(x + (px - 12) * sx, y + (py - 12) * sy, 24 * sx, 24 * sy, color);
                }

                var cx = sim.Collector16 / 16f;
                var half = sim.CollectorWidth / 2f;
                Rect(x + (cx - half) * sx, y + 472 * sy, sim.CollectorWidth * sx, 12 * sy, sim.PowerTicksLeft > 0 ? Warn : Accent);
            }
        }

        private static string RunTitle(string game)
        {
            switch (game)
            {
                case "snake": return "Snake";
                case "tower_drop": return "Tower Drop";
                case "uranium_rush": return "Uranium Rush";
                default: return game ?? string.Empty;
            }
        }

        private static string[] RunHelp(string game)
        {
            switch (game)
            {
                case "snake":
                    return new[] { "Arrows or W A S D turn the snake. Eat the yellow squares; don't hit a wall or yourself.", "10 points a square." };
                case "tower_drop":
                    return new[] { "Space, Enter or a click drops the moving row. Only what lands on the row below stays.", "10 points a row, 50 more at row 6, 1,000 for the top." };
                case "uranium_rush":
                    return new[] { "Move the mouse (or A and D) to catch the falling ore. Green uranium +1, grey stone -2, a yellow battery +2 and a wider collector for a while.", "The shift lasts one minute." };
                default:
                    return new string[0];
            }
        }
    }
}

// L7-14: the client mod's copy of L8's heimdall/src/Heimdall.Native.Arcade/TowerDropSim.cs (copied at e477f6f), so the
// panel plays with the very rules the node replays. Only the namespace differs. L8's file is the reference:
// verification\Test-ArcadeMirror.ps1 fails if the two drift (golden vectors). Do not edit here; re-copy.
using System;
using System.Collections.Generic;
using System.Text;

// L8 Tower Drop (heimdall/docs/ARCADE-DESIGN.md §4.3, §8.1 #15; "Stacker" is LAI Games'
// trade name): the ONE simulation shared by the client mod and the node plugin. The
// owner's rules from STACK (7x15 board, a row of 3 sweeping side to side, speed
// max(4, 16 - int(row x 0.8)) ticks per cell, width capped at 2 from row 5 and at 1 from
// row 10, minor prize past row 6, major prize at the top). Same constraints as SnakeSim.cs.

namespace HeimdallClient.Arcade
{
    /// <summary>
    /// Tower Drop, rules version <c>tower-drop/1</c>.
    /// <para>Board 7 wide, 15 high, row 0 at the bottom. 60 ticks per second. The moving row
    /// starts 3 wide. Each run has its own seed (L9-12 A2): the start column (0 to 4), the
    /// direction and the counter's starting value (0 to 15) come from it, in that order,
    /// and every new row's column, direction and counter start come from it too, so one run's input
    /// log fits no other run. A cell counter goes up every tick; when it
    /// reaches the speed it resets and the row moves one cell; a row that would leave the
    /// board turns round and moves two cells back (the owner's bounce).</para>
    /// <para>A drop given while <c>TickCount == t</c> resolves inside the tick that advances
    /// the counter to <c>t + 1</c>, after that tick's move (the owner's frame order). The cells
    /// resting on the row below (any cell on row 0) land; no cell landing ends the run. The
    /// landed width is the next row's width, capped at 2 from row 5 and at 1 from row 10, and
    /// the speed becomes <c>max(4, 16 - row x 4 / 5)</c>. Filling row 14 wins.</para>
    /// <para>Score: 10 per landed row, plus the owner's prizes: 50 once row 6 is reached and
    /// 1000 for the top. A run nobody finishes ends at <see cref="MaxTicks"/>.</para>
    /// </summary>
    public sealed class TowerDropSim
    {
        public const string RulesVersion = "tower-drop/1";
        public const int TicksPerSecond = 60;
        public const int Width = 7;
        public const int Height = 15;
        /// <summary>10 minutes; an unfinished run ends here.</summary>
        public const int MaxTicks = 36000;
        public const int PointsPerRow = 10;
        public const int MinorRow = 6;
        public const int MinorPoints = 50;
        public const int MajorPoints = 1000;

        /// <summary>Rows from which a drop's timing is sampled (a bot stopping at row 11 still gives 9).</summary>
        public const int TimedFromRow = 2;
        /// <summary>Rows reached from here are flagged <c>perfect-play</c> (L9-12 A2): a best unflagged score of 160.</summary>
        public const int PerfectRow = 12;

        private readonly bool[] landed = new bool[Width * Height];
        private readonly List<int> phases = new List<int>();
        private readonly List<int> phaseSpeeds = new List<int>();
        private readonly SnakeRng rng;
        private int lastMove;
        private int rowStart;
        private int row;
        private int x;
        private int width = 3;
        private int direction = 1;
        private int speed = 16;
        private int counter;
        private int tick;
        private bool dropPending;
        private int drops;
        private int misaligned;
        private bool dead;
        private bool won;
        private int endTick = -1;

        public int TickCount { get { return tick; } }
        /// <summary>The row the moving block is on (the number of rows landed).</summary>
        public int Row { get { return row; } }
        public int X { get { return x; } }
        public int RowWidth { get { return width; } }
        public int Speed { get { return speed; } }
        public bool Dead { get { return dead; } }
        public bool Won { get { return won; } }
        public bool Ended { get { return dead || won; } }
        public int EndTick { get { return endTick; } }
        public int Drops { get { return drops; } }
        /// <summary>Drops where part of the row missed the row below (the caps not counted).</summary>
        public int Misaligned { get { return misaligned; } }
        public bool DropPending { get { return dropPending; } }
        /// <summary>True when the next tick moves the row (a drop given now resolves after that move).</summary>
        public bool MovesNextTick { get { return counter + 1 >= speed; } }
        /// <summary>1 moving right, -1 moving left.</summary>
        public int Direction { get { return direction; } }
        /// <summary>The highest row reached (the rows landed).</summary>
        public int RowsLanded { get { return row; } }
        /// <summary>
        /// For each drop from row 2 up that landed every cell: the ticks between the row's
        /// last move (or its arrival, if later) and the drop resolving (0 = the same tick).
        /// </summary>
        public int PhaseCount { get { return phases.Count; } }
        public int PhaseAt(int i) { return phases[i]; }
        /// <summary>The row's move interval (ticks between moves) when drop <paramref name="i"/> was timed.</summary>
        public int PhaseSpeedAt(int i) { return phaseSpeeds[i]; }

        /// <summary>A run seeded with 64 hex characters (the first 8 bytes seed the generator, as for Snake).</summary>
        /// <exception cref="ArgumentException">The seed is not 64 hex characters.</exception>
        public TowerDropSim(string seedHex)
        {
            ulong state;
            if (!SnakeRng.TryParseSeed(seedHex, out state)) throw new ArgumentException("seed must be 64 hex characters", "seedHex");
            rng = new SnakeRng(state);
            x = rng.NextBelow(Width - 3 + 1);
            direction = rng.NextBelow(2) == 0 ? 1 : -1;
            counter = rng.NextBelow(16);
        }

        public int Score
        {
            get
            {
                int score = row * PointsPerRow;
                if (row >= MinorRow) score += MinorPoints;
                if (won) score += MajorPoints;
                return score;
            }
        }

        /// <summary>True when cell (cx, cy) has landed.</summary>
        public bool IsLanded(int cx, int cy)
        {
            if (cx < 0 || cy < 0 || cx >= Width || cy >= Height) return false;
            return landed[cy * Width + cx];
        }

        /// <summary>Drop the moving row on the next tick. False (ignored) once ended or when a drop is already waiting.</summary>
        public bool Drop()
        {
            if (dead || won || dropPending) return false;
            dropPending = true;
            return true;
        }

        public void Tick()
        {
            if (dead || won) return;
            tick++;
            counter++;
            if (counter >= speed)
            {
                counter = 0;
                lastMove = tick;
                x += direction;
                if (x + width > Width || x < 0)
                {
                    direction = -direction;
                    x += direction * 2;
                }
            }
            if (dropPending)
            {
                dropPending = false;
                Resolve();
            }
            if (!dead && !won && tick >= MaxTicks) End(false);
        }

        private void Resolve()
        {
            drops++;
            int count = 0;
            for (int i = 0; i < width; i++)
            {
                int cx = x + i;
                if (row == 0 || landed[(row - 1) * Width + cx])
                {
                    landed[row * Width + cx] = true;
                    count++;
                }
            }
            if (count == 0)
            {
                misaligned++;
                End(false);
                return;
            }
            if (count < width) misaligned++;
            else if (row >= TimedFromRow)
            {
                phases.Add(tick - Math.Max(lastMove, rowStart));
                phaseSpeeds.Add(speed);
            }
            width = count;
            row++;
            if (row == 5 && width > 2) width = 2;
            if (row == 10 && width > 1) width = 1;
            speed = Math.Max(4, 16 - row * 4 / 5);
            if (row >= Height)
            {
                End(true);
                return;
            }
            // The next row starts at a column, direction and counter value from the seed. In
            // the owner's script it kept the column, so pressing again at once always landed
            // in full: mashing the button stacked a perfect tower (found in L9-12 A2's fix).
            x = rng.NextBelow(Width - width + 1);
            direction = rng.NextBelow(2) == 0 ? 1 : -1;
            counter = rng.NextBelow(speed);
            rowStart = tick;
        }

        private void End(bool win)
        {
            if (win) won = true; else dead = true;
            endTick = tick;
        }
    }

    /// <summary>
    /// A Tower Drop input log: <c>"&lt;endTick&gt;;&lt;tick&gt;,&lt;tick&gt;,..."</c>, one tick per
    /// accepted drop (the TickCount when it was given), strictly increasing, each below the end
    /// tick; no drops is <c>"&lt;endTick&gt;;"</c>. At most 64 drops (a run has at most 15).
    /// </summary>
    public sealed class TowerDropLog
    {
        public const int MaxEntries = 64;
        public const int MaxTextLength = 1024;
        private readonly List<int> ticks = new List<int>();

        public int EndTick { get; set; }
        public int Count { get { return ticks.Count; } }
        public int TickAt(int i) { return ticks[i]; }

        public void Add(int tick)
        {
            if (tick < 0) throw new ArgumentException("tick must not be negative", "tick");
            if (ticks.Count > 0 && tick <= ticks[ticks.Count - 1]) throw new ArgumentException("ticks must increase", "tick");
            if (ticks.Count >= MaxEntries) throw new InvalidOperationException("input log is full");
            ticks.Add(tick);
        }

        public string Encode()
        {
            StringBuilder text = new StringBuilder(16 + ticks.Count * 6);
            LogText.AppendNumber(text, EndTick);
            text.Append(';');
            for (int i = 0; i < ticks.Count; i++)
            {
                if (i > 0) text.Append(',');
                LogText.AppendNumber(text, ticks[i]);
            }
            return text.ToString();
        }

        public static bool TryDecode(string text, out TowerDropLog log)
        {
            log = null;
            if (text == null || text.Length == 0 || text.Length > MaxTextLength) return false;
            int pos = 0;
            int end;
            if (!LogText.ReadNumber(text, ref pos, out end)) return false;
            if (pos >= text.Length || text[pos] != ';') return false;
            pos++;
            TowerDropLog result = new TowerDropLog();
            result.EndTick = end;
            while (pos < text.Length)
            {
                int tick;
                if (!LogText.ReadNumber(text, ref pos, out tick)) return false;
                if (result.ticks.Count > 0 && tick <= result.ticks[result.ticks.Count - 1]) return false;
                if (tick >= end) return false;
                if (result.ticks.Count >= MaxEntries) return false;
                result.ticks.Add(tick);
                if (pos == text.Length) break;
                if (text[pos] != ',') return false;
                pos++;
                if (pos == text.Length) return false;
            }
            log = result;
            return true;
        }
    }

    /// <summary>The client's recorder: logs only drops the sim accepts, at the current tick.</summary>
    public sealed class TowerDropRecorder
    {
        private readonly TowerDropSim sim;
        private readonly TowerDropLog log = new TowerDropLog();

        public TowerDropRecorder(string seedHex)
        {
            sim = new TowerDropSim(seedHex);
        }

        public TowerDropSim Sim { get { return sim; } }
        public TowerDropLog Log { get { return log; } }

        public bool Drop()
        {
            if (log.Count >= TowerDropLog.MaxEntries) return false;
            if (!sim.Drop()) return false;
            log.Add(sim.TickCount);
            return true;
        }

        public void Tick() { sim.Tick(); }

        public string Finish()
        {
            log.EndTick = sim.TickCount;
            return log.Encode();
        }
    }

    /// <summary>
    /// Node-side check of a Tower Drop run. Refusals: <c>bad-seed</c>, <c>rules-version</c>,
    /// <c>bad-log</c>, <c>too-long</c>, <c>too-fast</c>, <c>illegal-input</c>, <c>not-ended</c>.
    /// Flags (L9-12 A2):
    /// <list type="bullet">
    /// <item><c>perfect-play</c>: the run reached row 12 (the last three rows and the top). A
    /// deliberate miss lower down no longer hides a bot: the best unflagged score is 160.</item>
    /// <item><c>fast-reactions</c>: the timing of at least 8 full landings from row 2 up, judged
    /// as a distribution (<see cref="TimedLikeABot"/>, L9-13 #1): a bot drops at the same point
    /// of every rest, a person anywhere in it.</item>
    /// <item><c>every-tick</c>: as for every game.</item>
    /// </list>
    /// </summary>
    public static class TowerDropVerifier
    {
        public const int MinTimedDrops = 8;
        public const int FastPhaseTicks = 1;

        public static ReplayVerdict Verify(string seedHex, string rulesVersion, string encodedLog, long issuedAtUnixMs, long nowUnixMs)
        {
            if (rulesVersion != TowerDropSim.RulesVersion) return ReplayVerdict.Refuse("rules-version");
            ulong state;
            if (!SnakeRng.TryParseSeed(seedHex, out state)) return ReplayVerdict.Refuse("bad-seed");
            TowerDropLog log;
            if (!TowerDropLog.TryDecode(encodedLog, out log)) return ReplayVerdict.Refuse("bad-log");
            int end = log.EndTick;
            if (end > TowerDropSim.MaxTicks) return ReplayVerdict.Refuse("too-long");
            if (LogText.TooFast(end, issuedAtUnixMs, nowUnixMs)) return ReplayVerdict.Refuse("too-fast");

            TowerDropSim sim = new TowerDropSim(seedHex);
            int next = 0;
            List<int> inputTicks = new List<int>();
            for (int t = 0; t < end; t++)
            {
                if (sim.Ended) return ReplayVerdict.Refuse("not-ended");
                if (next < log.Count && log.TickAt(next) == t)
                {
                    if (!sim.Drop()) return ReplayVerdict.Refuse("illegal-input");
                    inputTicks.Add(t);
                    next++;
                }
                sim.Tick();
            }
            if (!sim.Ended || sim.EndTick != end) return ReplayVerdict.Refuse("not-ended");

            ReplayVerdict ok = new ReplayVerdict();
            ok.Ok = true;
            ok.Reason = "ok";
            ok.Score = sim.Score;
            ok.Ticks = sim.EndTick;
            ok.Won = sim.Won;
            ok.Flags = Flags(sim, inputTicks);
            return ok;
        }

        /// <summary>The flags of a finished run (shared with the tests).</summary>
        public static string[] Flags(TowerDropSim sim, List<int> inputTicks)
        {
            List<string> flags = new List<string>();
            if (sim.RowsLanded >= TowerDropSim.PerfectRow) flags.Add(ReplayFlags.PerfectPlay);
            List<int> timed = new List<int>();
            List<int> speeds = new List<int>();
            for (int i = 0; i < sim.PhaseCount; i++)
            {
                timed.Add(sim.PhaseAt(i));
                speeds.Add(sim.PhaseSpeedAt(i));
            }
            if (TimedLikeABot(timed, speeds)) flags.Add(ReplayFlags.FastReactions);
            if (inputTicks != null && ReplayFlags.InputsOnEveryTick(inputTicks)) flags.Add(ReplayFlags.EveryTick);
            return ReplayFlags.ToArray(flags);
        }

        /// <summary>
        /// L9-13 #1: the timing of the full landings from row 2 up, judged as a distribution
        /// (at least 8 of them). A person can't react inside a row's rest (4 to 15 ticks), so
        /// they drop by rhythm and their timing spreads over the whole rest. Flagged when:
        /// <list type="bullet">
        /// <item>the median is at most 1 tick after the move (the A3 rule); or</item>
        /// <item>at least 3 in 4 land in the first quarter of the rest (<c>4 x phase &lt; rest</c>):
        /// a person spread over the rest does this in about 1 run in 200; a bot that drops
        /// 2 ticks after each move and stops at row 11 does it every time; or</item>
        /// <item>at least 3 in 4 come the very same number of ticks after the move (a fixed
        /// wait, at any offset): a person's timing is never that regular.</item>
        /// </list>
        /// A bot that spreads its timing like a person is not caught here; the boards then
        /// split a tied prize (the board notes in <c>arcade_boards.rs</c>).
        /// </summary>
        public static bool TimedLikeABot(List<int> phases, List<int> speeds)
        {
            int n = phases.Count;
            if (n < MinTimedDrops) return false;
            List<int> sorted = new List<int>(phases);
            sorted.Sort();
            if (sorted[(n - 1) / 2] <= FastPhaseTicks) return true;
            int early = 0;
            for (int i = 0; i < n; i++)
            {
                if (4 * phases[i] < speeds[i]) early++;
            }
            if (early * 4 >= n * 3) return true;
            // The most drops at one and the same tick after the move.
            int same = 1, run = 1;
            for (int i = 1; i < n; i++)
            {
                run = sorted[i] == sorted[i - 1] ? run + 1 : 1;
                if (run > same) same = run;
            }
            return same * 4 >= n * 3;
        }
    }
}
// L7-14: the client mod's copy of L8's heimdall/src/Heimdall.Native.Arcade/SnakeSim.cs (copied at e477f6f), so the
// panel plays with the very rules the node replays. Only the namespace differs. L8's file is the reference:
// verification\Test-ArcadeMirror.ps1 fails if the two drift (golden vectors). Do not edit here; re-copy.
using System;
using System.Collections.Generic;
using System.Text;

// L8 Snake (heimdall/docs/ARCADE-DESIGN.md §4.3, §8.1 #14): the ONE simulation shared by
// the client mod (draws and records the run) and the node plugin (replays the input log
// and takes its own score). It must compile in both places, so it is written in the
// C# 5 subset and stays inside the Space Engineers ModAPI whitelist: no reflection, no
// threading, no IO, no System.Random, no floating point in the rules, no other project
// file. Integers and a private 64-bit generator only.

namespace HeimdallClient.Arcade
{
    /// <summary>
    /// Snake, rules version <c>snake/1</c>.
    /// <para>Board 20x20, x to the right, y down. Start body (5,10) head, (4,10), (3,10),
    /// heading right. 60 ticks per second; the snake steps when the tick counter reaches a
    /// multiple of 10 (first step at tick 10), i.e. 6 steps per second.</para>
    /// <para>Tick convention: <see cref="TickCount"/> starts at 0. Inputs given while
    /// <c>TickCount == t</c> belong to tick <c>t</c>; <see cref="Tick"/> then advances the
    /// counter to <c>t + 1</c> and steps if <c>t + 1</c> is a multiple of 10.</para>
    /// <para>A step: new head = head + heading; death if outside the board or on ANY current
    /// body cell (the tail included: it has not moved yet). Otherwise the head is inserted;
    /// on food, score += 10 and new food spawns uniformly among the free cells (never on the
    /// snake; no free cell left = the run is won); else the tail is removed.</para>
    /// </summary>
    public sealed class SnakeSim
    {
        public const string RulesVersion = "snake/1";
        public const int TicksPerSecond = 60;
        public const int TicksPerStep = 10;
        public const int Width = 20;
        public const int Height = 20;
        /// <summary>20 minutes of ticks; the node refuses longer runs.</summary>
        public const int MaxTicks = 72000;
        public const int PointsPerFood = 10;

        private const int Cells = Width * Height;

        // Body as a ring buffer of cell indices (y * Width + x): slot (start) is the tail,
        // slot (start + length - 1) is the head. occupied[] mirrors it for O(1) lookups.
        private readonly int[] body = new int[Cells];
        private readonly bool[] occupied = new bool[Cells];
        private int start;
        private int length;

        private readonly SnakeRng rng;
        private int headingX = 1;
        private int headingY;
        private int pendingX = 1;
        private int pendingY;
        private int food = -1;
        private int tick;
        private int score;
        private bool dead;
        private bool won;
        private int endTick = -1;
        private int foodSpawns;

        /// <summary>
        /// A new run. <paramref name="seedHex"/> is the run's 32-byte seed as 64 hex characters;
        /// its first 8 bytes (little-endian) seed the generator. The first food spawns here.
        /// </summary>
        /// <exception cref="ArgumentException">The seed is not 64 hex characters.</exception>
        public SnakeSim(string seedHex)
        {
            ulong state;
            if (!SnakeRng.TryParseSeed(seedHex, out state))
            {
                throw new ArgumentException("seed must be 64 hex characters", "seedHex");
            }
            rng = new SnakeRng(state);
            Push(Index(3, 10));
            Push(Index(4, 10));
            Push(Index(5, 10));
            SpawnFood();
        }

        /// <summary>Ticks simulated so far (0 at construction).</summary>
        public int TickCount { get { return tick; } }
        public int Score { get { return score; } }
        public bool Dead { get { return dead; } }
        public bool Won { get { return won; } }
        /// <summary>Dead or won: no further input or ticks change anything.</summary>
        public bool Ended { get { return dead || won; } }
        /// <summary>The tick at which the run ended (the TickCount after the fatal/winning step), or -1.</summary>
        public int EndTick { get { return endTick; } }
        public int Length { get { return length; } }
        /// <summary>How many times food has spawned (the initial food included).</summary>
        public int FoodSpawns { get { return foodSpawns; } }

        /// <summary>Food x, or -1 when no food is on the board (the run was won).</summary>
        public int FoodX { get { return food < 0 ? -1 : food % Width; } }
        /// <summary>Food y, or -1 when no food is on the board (the run was won).</summary>
        public int FoodY { get { return food < 0 ? -1 : food / Width; } }

        public int HeadX { get { return BodyX(0); } }
        public int HeadY { get { return BodyY(0); } }

        /// <summary>The current heading as 'U', 'D', 'L' or 'R'.</summary>
        public char Heading { get { return ToChar(headingX, headingY); } }
        /// <summary>The heading the next step will use (the last accepted input, else the heading).</summary>
        public char PendingHeading { get { return ToChar(pendingX, pendingY); } }

        /// <summary>X of body cell <paramref name="i"/>; 0 is the head, Length - 1 the tail.</summary>
        public int BodyX(int i) { return CellAt(i) % Width; }
        /// <summary>Y of body cell <paramref name="i"/>; 0 is the head, Length - 1 the tail.</summary>
        public int BodyY(int i) { return CellAt(i) / Width; }

        /// <summary>True when (x, y) is a body cell.</summary>
        public bool IsBody(int x, int y)
        {
            if (x < 0 || y < 0 || x >= Width || y >= Height) return false;
            return occupied[Index(x, y)];
        }

        /// <summary>
        /// A direction change for the next step: 'U', 'D', 'L' or 'R'. Accepted only when it
        /// is perpendicular to the CURRENT heading (never a reversal, never the same direction),
        /// judged against the current heading even if another input is already pending; the
        /// last accepted input before a step wins. False (ignored) otherwise or once ended.
        /// </summary>
        public bool Input(char dir)
        {
            if (dead || won) return false;
            int dx, dy;
            if (!TryDirection(dir, out dx, out dy)) return false;
            if (dx == headingX && dy == headingY) return false;
            if (dx == -headingX && dy == -headingY) return false;
            pendingX = dx;
            pendingY = dy;
            return true;
        }

        /// <summary>Advance one tick; steps the snake when the new tick count is a multiple of 10.</summary>
        public void Tick()
        {
            if (dead || won) return;
            tick++;
            if (tick % TicksPerStep != 0) return;
            Step();
        }

        private void Step()
        {
            headingX = pendingX;
            headingY = pendingY;
            int head = body[(start + length - 1) % Cells];
            int nx = head % Width + headingX;
            int ny = head / Width + headingY;
            if (nx < 0 || ny < 0 || nx >= Width || ny >= Height)
            {
                End(false);
                return;
            }
            int next = Index(nx, ny);
            if (occupied[next])
            {
                End(false);
                return;
            }
            Push(next);
            if (next == food)
            {
                score += PointsPerFood;
                SpawnFood();
            }
            else
            {
                occupied[body[start]] = false;
                start = (start + 1) % Cells;
                length--;
            }
        }

        private void SpawnFood()
        {
            int free = Cells - length;
            if (free <= 0)
            {
                food = -1;
                End(true);
                return;
            }
            int pick = rng.NextBelow(free);
            for (int c = 0; c < Cells; c++)
            {
                if (occupied[c]) continue;
                if (pick == 0)
                {
                    food = c;
                    foodSpawns++;
                    return;
                }
                pick--;
            }
            // Unreachable: free counts exactly the unoccupied cells.
            food = -1;
            End(true);
        }

        private void End(bool win)
        {
            if (win) won = true; else dead = true;
            endTick = tick;
        }

        private void Push(int cell)
        {
            body[(start + length) % Cells] = cell;
            occupied[cell] = true;
            length++;
        }

        private int CellAt(int i)
        {
            if (i < 0 || i >= length) throw new ArgumentOutOfRangeException("i");
            return body[(start + length - 1 - i) % Cells];
        }

        private static int Index(int x, int y) { return y * Width + x; }

        internal static bool TryDirection(char dir, out int dx, out int dy)
        {
            dx = 0;
            dy = 0;
            switch (dir)
            {
                case 'U': dy = -1; return true;
                case 'D': dy = 1; return true;
                case 'L': dx = -1; return true;
                case 'R': dx = 1; return true;
                default: return false;
            }
        }

        private static char ToChar(int dx, int dy)
        {
            if (dx > 0) return 'R';
            if (dx < 0) return 'L';
            return dy < 0 ? 'U' : 'D';
        }
    }

    /// <summary>
    /// The run's generator: splitmix64 over a 64-bit state, with an unbiased bounded draw
    /// (rejection). Integer only, so the client and the node agree bit for bit.
    /// </summary>
    internal sealed class SnakeRng
    {
        private const ulong ZeroSeedReplacement = 0x9E3779B97F4A7C15UL;
        private ulong state;

        public SnakeRng(ulong seed)
        {
            state = seed == 0 ? ZeroSeedReplacement : seed;
        }

        public ulong Next()
        {
            unchecked
            {
                state += 0x9E3779B97F4A7C15UL;
                ulong z = state;
                z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9UL;
                z = (z ^ (z >> 27)) * 0x94D049BB133111EBUL;
                return z ^ (z >> 31);
            }
        }

        /// <summary>Uniform in [0, bound): draws below 2^64 mod bound are rejected.</summary>
        public int NextBelow(int bound)
        {
            if (bound <= 0) throw new ArgumentOutOfRangeException("bound");
            ulong b = (ulong)bound;
            ulong threshold;
            unchecked { threshold = (0UL - b) % b; }
            while (true)
            {
                ulong r = Next();
                if (r >= threshold) return (int)(r % b);
            }
        }

        /// <summary>64 hex characters; the first 8 bytes, little-endian, become the state.</summary>
        public static bool TryParseSeed(string seedHex, out ulong state)
        {
            state = 0;
            if (seedHex == null || seedHex.Length != 64) return false;
            for (int i = 0; i < 64; i++)
            {
                if (HexValue(seedHex[i]) < 0) return false;
            }
            for (int i = 0; i < 8; i++)
            {
                ulong b = (ulong)(HexValue(seedHex[2 * i]) * 16 + HexValue(seedHex[2 * i + 1]));
                state |= b << (8 * i);
            }
            return true;
        }

        private static int HexValue(char c)
        {
            if (c >= '0' && c <= '9') return c - '0';
            if (c >= 'a' && c <= 'f') return c - 'a' + 10;
            if (c >= 'A' && c <= 'F') return c - 'A' + 10;
            return -1;
        }
    }

    /// <summary>
    /// The input log, the only thing the client sends for a Snake run.
    /// <para>Text format: <c>"&lt;endTick&gt;;&lt;tick&gt;&lt;dir&gt;,&lt;tick&gt;&lt;dir&gt;,..."</c>,
    /// e.g. <c>"1234;35U,80L,141D"</c>; no entries is <c>"1234;"</c>. Numbers are plain
    /// decimal without sign or leading zeros; dir is one of U, D, L, R.</para>
    /// <para>Tick convention: an entry <c>(t, d)</c> means <c>Input(d)</c> was called while
    /// <c>TickCount == t</c>, i.e. BEFORE the tick that advances the counter to <c>t + 1</c>.
    /// Replay: for t = 0 .. endTick - 1, apply every entry of tick t in order, then Tick().
    /// endTick is the TickCount at which the run ended (died or won).</para>
    /// <para>Limits: ticks non-decreasing, every tick in [0, endTick) (an entry at or after
    /// the end tick would come after the run ended), at most 4000 entries, at most 32 KB of text.</para>
    /// </summary>
    public sealed class SnakeLog
    {
        public const int MaxEntries = 4000;
        public const int MaxTextLength = 32 * 1024;
        private const int MaxNumberDigits = 9;

        private readonly List<int> ticks = new List<int>();
        private readonly List<char> dirs = new List<char>();

        /// <summary>The tick at which the run ended (see the class remarks).</summary>
        public int EndTick { get; set; }
        public int Count { get { return ticks.Count; } }
        public int TickAt(int i) { return ticks[i]; }
        public char DirAt(int i) { return dirs[i]; }

        /// <summary>Append an input given at <paramref name="tick"/>.</summary>
        /// <exception cref="ArgumentException">Bad direction, negative or decreasing tick.</exception>
        /// <exception cref="InvalidOperationException">More than 4000 entries.</exception>
        public void Add(int tick, char dir)
        {
            int dx, dy;
            if (!SnakeSim.TryDirection(dir, out dx, out dy)) throw new ArgumentException("dir must be U, D, L or R", "dir");
            if (tick < 0) throw new ArgumentException("tick must not be negative", "tick");
            if (ticks.Count > 0 && tick < ticks[ticks.Count - 1]) throw new ArgumentException("ticks must not decrease", "tick");
            if (ticks.Count >= MaxEntries) throw new InvalidOperationException("input log is full");
            ticks.Add(tick);
            dirs.Add(dir);
        }

        public string Encode()
        {
            StringBuilder text = new StringBuilder(16 + ticks.Count * 6);
            AppendNumber(text, EndTick);
            text.Append(';');
            for (int i = 0; i < ticks.Count; i++)
            {
                if (i > 0) text.Append(',');
                AppendNumber(text, ticks[i]);
                text.Append(dirs[i]);
            }
            return text.ToString();
        }

        /// <summary>Strict decode; false for anything outside the format or its limits.</summary>
        public static bool TryDecode(string text, out SnakeLog log)
        {
            log = null;
            if (text == null || text.Length == 0 || text.Length > MaxTextLength) return false;
            int pos = 0;
            int endTick;
            if (!ReadNumber(text, ref pos, out endTick)) return false;
            if (pos >= text.Length || text[pos] != ';') return false;
            pos++;
            SnakeLog result = new SnakeLog();
            result.EndTick = endTick;
            if (pos == text.Length)
            {
                log = result;
                return true;
            }
            while (true)
            {
                int tick;
                if (!ReadNumber(text, ref pos, out tick)) return false;
                if (pos >= text.Length) return false;
                char dir = text[pos];
                int dx, dy;
                if (!SnakeSim.TryDirection(dir, out dx, out dy)) return false;
                pos++;
                if (result.ticks.Count > 0 && tick < result.ticks[result.ticks.Count - 1]) return false;
                if (tick >= endTick) return false;
                if (result.ticks.Count >= MaxEntries) return false;
                result.ticks.Add(tick);
                result.dirs.Add(dir);
                if (pos == text.Length) break;
                if (text[pos] != ',') return false;
                pos++;
            }
            log = result;
            return true;
        }

        private static bool ReadNumber(string text, ref int pos, out int value)
        {
            value = 0;
            int begin = pos;
            while (pos < text.Length && text[pos] >= '0' && text[pos] <= '9')
            {
                if (pos - begin >= MaxNumberDigits) return false;
                value = value * 10 + (text[pos] - '0');
                pos++;
            }
            int digits = pos - begin;
            if (digits == 0) return false;
            if (digits > 1 && text[begin] == '0') return false;
            return true;
        }

        private static void AppendNumber(StringBuilder text, int value)
        {
            if (value < 0) throw new InvalidOperationException("negative number in the input log");
            if (value == 0)
            {
                text.Append('0');
                return;
            }
            char[] digits = new char[10];
            int n = 0;
            while (value > 0)
            {
                digits[n++] = (char)('0' + value % 10);
                value /= 10;
            }
            while (n > 0) text.Append(digits[--n]);
        }
    }

    /// <summary>
    /// The client's recorder: wraps a <see cref="SnakeSim"/> and a <see cref="SnakeLog"/>,
    /// logging only ACCEPTED inputs at the current tick, so the log replays exactly.
    /// </summary>
    public sealed class SnakeRecorder
    {
        private readonly SnakeSim sim;
        private readonly SnakeLog log = new SnakeLog();

        public SnakeRecorder(string seedHex)
        {
            sim = new SnakeSim(seedHex);
        }

        public SnakeSim Sim { get { return sim; } }
        public SnakeLog Log { get { return log; } }

        /// <summary>Give an input now; logged (at the current TickCount) only when the sim accepts it.</summary>
        public bool Input(char dir)
        {
            if (log.Count >= SnakeLog.MaxEntries) return false;
            if (!sim.Input(dir)) return false;
            log.Add(sim.TickCount, dir);
            return true;
        }

        public void Tick() { sim.Tick(); }

        /// <summary>The encoded log; its end tick is the TickCount now (the end tick once the run ended).</summary>
        public string Finish()
        {
            log.EndTick = sim.TickCount;
            return log.Encode();
        }
    }

    /// <summary>The node's verdict on a Snake run.</summary>
    public sealed class SnakeVerdict
    {
        public bool Ok;
        /// <summary>"ok", or a short kebab-case refusal code.</summary>
        public string Reason;
        /// <summary>The replay's own score (0 when refused).</summary>
        public int Score;
        /// <summary>The replayed end tick (0 when refused before replay).</summary>
        public int Ticks;
        public bool Won;
        /// <summary>
        /// A3 bot and perfect-play flags (<see cref="ReplayFlags"/>): <c>every-tick</c> and
        /// <c>fast-reactions</c> (the first turn after each new food, median under 150 ms
        /// over at least 20 foods). Empty for an ordinary run.
        /// </summary>
        public string[] Flags = new string[0];
    }

    /// <summary>
    /// Node-side check of a Snake run (design §4.3). There is deliberately no score input:
    /// the score is always the replay's own.
    /// </summary>
    public static class SnakeVerifier
    {
        /// <summary>
        /// Refusal codes: <c>bad-seed</c>, <c>rules-version</c>, <c>bad-log</c>, <c>too-long</c>
        /// (end tick &gt; MaxTicks), <c>too-fast</c> (end tick &gt; elapsed ms x 60 / 1000 x 1.10 + 60),
        /// <c>illegal-input</c> (an entry the sim refuses at its tick), <c>not-ended</c> (the
        /// replay did not die or win exactly at the end tick).
        /// </summary>
        public static SnakeVerdict Verify(string seedHex, string rulesVersion, string encodedLog,
                                          long issuedAtUnixMs, long nowUnixMs)
        {
            if (rulesVersion != SnakeSim.RulesVersion) return Refuse("rules-version");
            ulong state;
            if (!SnakeRng.TryParseSeed(seedHex, out state)) return Refuse("bad-seed");
            SnakeLog log;
            if (!SnakeLog.TryDecode(encodedLog, out log)) return Refuse("bad-log");
            int end = log.EndTick;
            if (end > SnakeSim.MaxTicks) return Refuse("too-long");
            if ((long)end > AllowedTicks(issuedAtUnixMs, nowUnixMs)) return Refuse("too-fast");

            SnakeSim sim = new SnakeSim(seedHex);
            int next = 0;
            // A3 flags: the ticks with input, and how soon the first turn follows each new food.
            List<int> inputTicks = new List<int>();
            List<int> reactions = new List<int>();
            int spawns = sim.FoodSpawns;
            int spawnTick = -1;
            for (int t = 0; t < end; t++)
            {
                if (sim.Ended) return Refuse("not-ended");
                while (next < log.Count && log.TickAt(next) == t)
                {
                    if (!sim.Input(log.DirAt(next))) return Refuse("illegal-input");
                    inputTicks.Add(t);
                    if (spawnTick >= 0)
                    {
                        reactions.Add(t - spawnTick);
                        spawnTick = -1;
                    }
                    next++;
                }
                sim.Tick();
                if (sim.FoodSpawns != spawns)
                {
                    spawns = sim.FoodSpawns;
                    spawnTick = sim.TickCount;
                }
            }
            if (!sim.Ended || sim.EndTick != end) return Refuse("not-ended");

            List<string> flags = new List<string>();
            if (ReplayFlags.InputsOnEveryTick(inputTicks)) flags.Add(ReplayFlags.EveryTick);
            if (ReplayFlags.ReactsTooFast(reactions)) flags.Add(ReplayFlags.FastReactions);

            SnakeVerdict ok = new SnakeVerdict();
            ok.Ok = true;
            ok.Reason = "ok";
            ok.Score = sim.Score;
            ok.Ticks = sim.EndTick;
            ok.Won = sim.Won;
            ok.Flags = flags.ToArray();
            return ok;
        }

        /// <summary>The most ticks the elapsed wall-clock time allows: ms x 66 / 1000 + 60 (60/s plus 10 %, plus one second).</summary>
        public static long AllowedTicks(long issuedAtUnixMs, long nowUnixMs)
        {
            long elapsed = nowUnixMs - issuedAtUnixMs;
            if (elapsed < 0) elapsed = 0;
            if (elapsed > 1000000000000L) elapsed = 1000000000000L;
            return elapsed * 66 / 1000 + 60;
        }

        private static SnakeVerdict Refuse(string reason)
        {
            SnakeVerdict v = new SnakeVerdict();
            v.Ok = false;
            v.Reason = reason;
            return v;
        }
    }
}

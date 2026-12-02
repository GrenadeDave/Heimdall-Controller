using System;
using System.Collections.Generic;
using System.Text;
using Heimdall.Native.Arcade;

// Offline proof for L8 A3's replayed games (heimdall/src/Heimdall.Native.Arcade/TowerDropSim.cs,
// UraniumRushSim.cs, ArcadeReplay.cs; ARCADE-DESIGN.md §4.3, §8.1 #15-16): the node's replay
// equals the client's result on 1,000 recorded runs per game, forged logs are refused,
// fast-forwarded runs are refused, the owner's rules hold, and the bot and perfect-play flags
// fire on bots and stay quiet on ordinary play. Compiled with the framework csc /langversion:5.

internal static class HeimdallArcadeReplayTests
{
    private static int passed;
    private static int failed;
    private const long Issued = 1000000000000L;

    private static int Main(string[] args)
    {
        Run("tower-replay-equals-client-1000-runs", TowerReplayEqualsClient);
        Run("tower-seeded-start", TowerSeededStart);
        Run("tower-stored-log-fits-no-other-run", TowerStoredLogFitsNoOtherRun);
        Run("tower-owner-bounce", TowerBounce);
        Run("tower-owner-speed-curve", TowerSpeedCurve);
        Run("tower-width-caps-rows-5-and-10", TowerWidthCaps);
        Run("tower-miss-ends-run", TowerMissEnds);
        Run("tower-win-score-and-perfect-flag", TowerWinPerfect);
        Run("tower-deliberate-miss-still-flagged", TowerDeliberateMissStillFlagged);
        Run("tower-person-timing-not-flagged", TowerPersonTimingNotFlagged);
        Run("tower-steady-bot-below-the-line-flagged", TowerSteadyBotFlagged);
        Run("tower-spread-timing-rarely-flagged", TowerSpreadTimingRarelyFlagged);
        Run("controller-vectors", ControllerVectors);
        Run("tower-timeout-ends-run", TowerTimeout);
        Run("tower-forged-logs", TowerForged);
        Run("tower-too-fast-and-too-long", TowerTooFast);
        Run("tower-bad-logs", TowerBadLogs);
        Run("rush-replay-equals-client-1000-runs", RushReplayEqualsClient);
        Run("rush-shift-ends-at-3600", RushShiftEnds);
        Run("rush-determinism", RushDeterminism);
        Run("rush-collector-stays-on-field", RushCollectorClamp);
        Run("rush-owner-scoring", RushScoring);
        Run("rush-speed-cap", RushSpeedCap);
        Run("rush-forged-logs", RushForged);
        Run("rush-bad-logs", RushBadLogs);
        Run("rush-bot-flagged-ordinary-not", RushPerfectFlag);
        Run("flags-every-tick-window", FlagsEveryTick);
        Run("flags-fast-reactions-median", FlagsFastReactions);
        Run("snake-bot-flagged-fast-reactions", SnakeBotFlagged);
        Run("snake-slow-player-not-flagged", SnakeSlowNotFlagged);

        Console.WriteLine("replay-tests passed=" + passed + " failed=" + failed);
        return failed;
    }

    // ---------------------------------------------------------------- harness

    private sealed class TestFailure : Exception
    {
        public TestFailure(string message) : base(message) { }
    }

    private static void Run(string name, Action test)
    {
        try
        {
            test();
            passed++;
            Console.WriteLine("pass " + name);
        }
        catch (TestFailure f)
        {
            failed++;
            Console.WriteLine("FAIL " + name + " :: " + f.Message);
        }
        catch (Exception e)
        {
            failed++;
            Console.WriteLine("FAIL " + name + " :: " + e.GetType().Name + ": " + e.Message);
        }
    }

    private static void Check(bool condition, string detail)
    {
        if (!condition) throw new TestFailure(detail);
    }

    private static void Equal<T>(T expected, T actual, string what)
    {
        if (!EqualityComparer<T>.Default.Equals(expected, actual))
        {
            throw new TestFailure(what + ": expected " + expected + " got " + actual);
        }
    }

    /// <summary>Wall-clock time that allows any run (an hour).</summary>
    private static long Later { get { return Issued + 3600000L; } }

    private static string Seed(int i)
    {
        return i.ToString("x8") + new string('c', 56);
    }

    private static string Flags(string[] flags)
    {
        return string.Join("|", flags);
    }

    // ---------------------------------------------------------------- tower drop

    /// <summary>Plays with random waits between drops (a person's timing), to the end.</summary>
    private static TowerDropRecorder TowerRandom(string seed, Random random)
    {
        TowerDropRecorder recorder = new TowerDropRecorder(seed);
        int wait = random.Next(0, 120);
        while (!recorder.Sim.Ended)
        {
            if (wait-- <= 0 && !recorder.Sim.DropPending)
            {
                recorder.Drop();
                wait = random.Next(10, 140);
            }
            recorder.Tick();
        }
        return recorder;
    }

    /// <summary>Where the row is after the next tick (the owner's bounce).</summary>
    private static int NextX(TowerDropSim sim)
    {
        if (!sim.MovesNextTick) return sim.X;
        int x = sim.X + sim.Direction;
        if (x + sim.RowWidth > TowerDropSim.Width || x < 0) x = sim.X - sim.Direction;
        return x;
    }

    /// <summary>Whether a drop given now lands every cell.</summary>
    private static bool AlignedNext(TowerDropSim sim)
    {
        if (sim.Row == 0) return true;
        int x = NextX(sim);
        for (int i = 0; i < sim.RowWidth; i++)
        {
            if (!sim.IsLanded(x + i, sim.Row - 1)) return false;
        }
        return true;
    }

    /// <summary>
    /// A bot that drops only on a full landing. <paramref name="stopRow"/>: miss on purpose
    /// there (0 = never). <paramref name="missRow"/>: one deliberate partial landing there
    /// (0 = none), the way L9-12 A2 hid a bot from the old flag. <paramref name="random"/>
    /// (optional): wait a random 2 to (rest - 1) ticks into each rest, like a person.
    /// </summary>
    private static TowerDropRecorder TowerBot(string seed, int stopRow, int missRow, Random random)
    {
        TowerDropRecorder recorder = new TowerDropRecorder(seed);
        int restTicks = -1;
        int waitFor = 0;
        int lastX = int.MinValue;
        int lastRow = -1;
        while (!recorder.Sim.Ended)
        {
            TowerDropSim sim = recorder.Sim;
            if (sim.X != lastX || sim.Row != lastRow)
            {
                lastX = sim.X;
                lastRow = sim.Row;
                restTicks = 0;
                waitFor = random == null ? 0 : random.Next(2, Math.Max(3, sim.Speed - 1));
            }
            else
            {
                restTicks++;
            }
            bool stop = stopRow > 0 && sim.Row == stopRow;
            bool partial = missRow > 0 && sim.Row == missRow;
            bool want;
            if (stop)
            {
                // Miss: drop when the row will rest fully off the row below.
                want = !sim.MovesNextTick && !Overlaps(sim, sim.X);
            }
            else if (partial)
            {
                want = !sim.MovesNextTick && Overlaps(sim, sim.X) && !AlignedNext(sim);
            }
            else
            {
                want = AlignedNext(sim) && (random == null ? true : restTicks >= waitFor && !sim.MovesNextTick);
            }
            if (want && !sim.DropPending && sim.TickCount > 20) recorder.Drop();
            recorder.Tick();
        }
        return recorder;
    }

    private static bool Overlaps(TowerDropSim sim, int x)
    {
        for (int i = 0; i < sim.RowWidth; i++) if (sim.IsLanded(x + i, sim.Row - 1)) return true;
        return false;
    }

    private static ReplayVerdict Replay(string seed, TowerDropRecorder recorder)
    {
        return TowerDropVerifier.Verify(seed, TowerDropSim.RulesVersion, recorder.Finish(), Issued, Later);
    }

    private static void TowerReplayEqualsClient()
    {
        Random random = new Random(1501);
        int flagged = 0;
        for (int i = 0; i < 1000; i++)
        {
            string seed = Seed(5000 + i);
            TowerDropRecorder recorder = TowerRandom(seed, random);
            string log = recorder.Finish();
            ReplayVerdict verdict = TowerDropVerifier.Verify(seed, TowerDropSim.RulesVersion, log, Issued, Later);
            Check(verdict.Ok, "run " + i + " refused: " + verdict.Reason + " log " + log);
            Equal(recorder.Sim.Score, verdict.Score, "run " + i + " score");
            Equal(recorder.Sim.EndTick, verdict.Ticks, "run " + i + " ticks");
            Equal(recorder.Sim.Won, verdict.Won, "run " + i + " won");
            if (verdict.Flags.Length > 0) flagged++;
        }
        Equal(0, flagged, "person-like runs flagged");
    }

    private static void TowerSeededStart()
    {
        bool[] columns = new bool[5];
        bool left = false, right = false;
        for (int i = 0; i < 200; i++)
        {
            TowerDropSim sim = new TowerDropSim(Seed(i));
            Check(sim.X >= 0 && sim.X <= 4, "start column " + sim.X);
            columns[sim.X] = true;
            if (sim.Direction > 0) right = true; else left = true;
        }
        Check(Array.IndexOf(columns, false) < 0 && left && right, "the seed picks every column and both directions");
        Check(new TowerDropSim(Seed(3)).X == new TowerDropSim(Seed(3)).X, "the same seed starts the same");
    }

    private static void TowerStoredLogFitsNoOtherRun()
    {
        // L9-12 A2: one stored winning log no longer wins every week.
        string seed = Seed(42);
        TowerDropRecorder bot = TowerBot(seed, 0, 0, null);
        Check(bot.Sim.Won, "the bot wins its own seed");
        string log = bot.Finish();
        int sameWins = 0;
        for (int i = 0; i < 100; i++)
        {
            ReplayVerdict other = TowerDropVerifier.Verify(Seed(6000 + i), TowerDropSim.RulesVersion, log, Issued, Later);
            if (other.Ok && other.Won) sameWins++;
        }
        Equal(0, sameWins, "the stored log wins on other seeds");
    }

    private static void TowerBounce()
    {
        for (int s = 0; s < 50; s++)
        {
            TowerDropSim sim = new TowerDropSim(Seed(s));
            int last = sim.X;
            for (int t = 0; t < 16 * 20; t++)
            {
                sim.Tick();
                int step = sim.X - last;
                // A move is one cell, or the owner's bounce (one cell back from the edge).
                Check(step >= -1 && step <= 1 && sim.X >= 0 && sim.X + 3 <= TowerDropSim.Width, "seed " + s + " x " + last + " -> " + sim.X);
                last = sim.X;
            }
        }
    }

    private static void TowerSpeedCurve()
    {
        for (int row = 0; row <= 15; row++)
        {
            int owner = Math.Max(4, 16 - (int)(row * 0.8f));
            int ours = Math.Max(4, 16 - row * 4 / 5);
            Equal(owner, ours, "speed at row " + row);
        }
        TowerDropRecorder bot = TowerBot(Seed(7), 0, 0, null);
        Check(bot.Sim.Won, "the aligned bot wins");
        Equal(4, bot.Sim.Speed, "top speed");
    }

    private static void TowerWidthCaps()
    {
        TowerDropSim sim = TowerBot(Seed(8), 0, 0, null).Sim;
        int row4 = 0, row5 = 0, row10 = 0;
        for (int x = 0; x < TowerDropSim.Width; x++)
        {
            if (sim.IsLanded(x, 4)) row4++;
            if (sim.IsLanded(x, 5)) row5++;
            if (sim.IsLanded(x, 10)) row10++;
        }
        Equal(3, row4, "cells on row 4 (no cap yet)");
        Equal(2, row5, "cells on row 5");
        Equal(1, row10, "cells on row 10");
    }

    private static void TowerMissEnds()
    {
        TowerDropRecorder recorder = TowerBot(Seed(9), 1, 0, null);
        Check(recorder.Sim.Dead, "a drop that lands nothing ends the run");
        Equal(10, recorder.Sim.Score, "one row");
        ReplayVerdict verdict = Replay(Seed(9), recorder);
        Check(verdict.Ok && verdict.Score == 10 && !verdict.Won, "replayed: " + verdict.Reason);
    }

    private static void TowerWinPerfect()
    {
        TowerDropRecorder bot = TowerBot(Seed(10), 0, 0, null);
        Check(bot.Sim.Won, "bot wins");
        Equal(15 * 10 + 50 + 1000, bot.Sim.Score, "score at the top");
        ReplayVerdict verdict = Replay(Seed(10), bot);
        Check(verdict.Ok && verdict.Won, "bot run verified: " + verdict.Reason);
        Check(Array.IndexOf(verdict.Flags, "perfect-play") >= 0 && Array.IndexOf(verdict.Flags, "fast-reactions") >= 0, "bot flags: " + Flags(verdict.Flags));
    }

    private static void TowerDeliberateMissStillFlagged()
    {
        // L9-12 A2: a bot that loses one cell on purpose (row 3) and wins: still flagged.
        TowerDropRecorder bot = TowerBot(Seed(11), 0, 3, null);
        Check(bot.Sim.Won && bot.Sim.Misaligned >= 1, "won with a deliberate miss (misaligned " + bot.Sim.Misaligned + ")");
        Check(Array.IndexOf(Replay(Seed(11), bot).Flags, "perfect-play") >= 0, "perfect-play on the 1200 run");
        // A bot stopping at row 11 (160, the best unflagged score) but dropping instantly: fast-reactions.
        TowerDropRecorder low = TowerBot(Seed(12), 11, 0, null);
        Equal(160, low.Sim.Score, "stopped at row 11");
        Equal("fast-reactions", Flags(Replay(Seed(12), low).Flags), "instant drops below the line");
        // Reaching row 12 is flagged whatever the timing.
        TowerDropRecorder twelve = TowerBot(Seed(13), 12, 0, new Random(4));
        Equal(170, twelve.Sim.Score, "stopped at row 12");
        Check(Array.IndexOf(Replay(Seed(13), twelve).Flags, "perfect-play") >= 0, "row 12 flagged");
    }

    /// <summary>A Random that always answers <c>Next(a, b)</c> with one value (a bot's fixed wait).</summary>
    private sealed class FixedRandom : Random
    {
        private readonly int value;
        public FixedRandom(int value) { this.value = value; }
        public override int Next(int minValue, int maxValue) { return value; }
    }

    /// <summary>A Random whose <c>Next(a, b)</c> is uniform over the whole rest, from 1 tick (a person dropping by rhythm).</summary>
    private sealed class WholeRest : Random
    {
        public WholeRest(int seed) : base(seed) { }
        public override int Next(int minValue, int maxValue) { return base.Next(1, maxValue + 1); }
    }

    private static void TowerSteadyBotFlagged()
    {
        // L9-13 #1: a bot that knows the seed, drops a fixed 2 to 6 ticks after each move and
        // stops at row 11 (160, the best unflagged score) is flagged fast-reactions.
        for (int wait = 2; wait <= 6; wait++)
        {
            for (int s = 0; s < 20; s++)
            {
                string seed = Seed(1300 + 20 * wait + s);
                TowerDropRecorder bot = TowerBot(seed, 11, 0, new FixedRandom(wait));
                Equal(160, bot.Sim.Score, "wait " + wait + " seed " + s + " score");
                Equal("fast-reactions", Flags(Replay(seed, bot).Flags), "wait " + wait + " seed " + s);
            }
        }
    }

    private static void TowerSpreadTimingRarelyFlagged()
    {
        // A person's rhythm spreads drops over the whole rest: flagged in at most 1 run in 100.
        Random random = new WholeRest(31);
        int flagged = 0;
        for (int s = 0; s < 400; s++)
        {
            string seed = Seed(2000 + s);
            TowerDropRecorder run = TowerBot(seed, 11, 0, random);
            if (Flags(Replay(seed, run).Flags).Length > 0) flagged++;
        }
        Check(flagged <= 4, "spread timing flagged in " + flagged + " of 400");
    }

    private static void TowerPersonTimingNotFlagged()
    {
        // Full landings with a person's timing (2 or more ticks into each rest), stopping at row 11.
        Random random = new Random(21);
        for (int s = 0; s < 40; s++)
        {
            TowerDropRecorder run = TowerBot(Seed(800 + s), 11, 0, random);
            Equal(160, run.Sim.Score, "seed " + s + " score");
            Equal(string.Empty, Flags(Replay(Seed(800 + s), run).Flags), "seed " + s + " flags");
        }
    }

    private static void TowerTimeout()
    {
        TowerDropRecorder recorder = new TowerDropRecorder(Seed(14));
        while (!recorder.Sim.Ended) recorder.Tick();
        Equal(TowerDropSim.MaxTicks, recorder.Sim.EndTick, "end tick");
        Check(recorder.Sim.Dead && recorder.Sim.Score == 0, "timed out with nothing");
        string log = recorder.Finish();
        Equal("36000;", log, "log");
        Check(TowerDropVerifier.Verify(Seed(14), TowerDropSim.RulesVersion, log, Issued, Later).Ok, "timeout verified");
    }

    private static void TowerForged()
    {
        string seed = Seed(15);
        TowerDropRecorder bot = TowerBot(seed, 0, 0, null);
        string log = bot.Finish();
        string rest = log.Substring(log.IndexOf(';') + 1);
        int end = bot.Sim.EndTick;
        Check(!TowerDropVerifier.Verify(seed, TowerDropSim.RulesVersion, (end - 1) + ";" + rest, Issued, Later).Ok, "end cut short");
        Equal("not-ended", TowerDropVerifier.Verify(seed, TowerDropSim.RulesVersion, (end + 1) + ";" + rest, Issued, Later).Reason, "end one late");
        string[] ticks = rest.Split(',');
        ticks[ticks.Length - 1] = (int.Parse(ticks[ticks.Length - 1]) - 1).ToString();
        ReplayVerdict moved = TowerDropVerifier.Verify(seed, TowerDropSim.RulesVersion, end + ";" + string.Join(",", ticks), Issued, Later);
        Check(!moved.Ok || moved.Score != bot.Sim.Score || moved.Ticks != end, "a moved drop is not the same run");
        Equal("not-ended", TowerDropVerifier.Verify(seed, TowerDropSim.RulesVersion, "100;", Issued, Later).Reason, "no drops, early end");
        Equal("rules-version", TowerDropVerifier.Verify(seed, "tower-drop/0", log, Issued, Later).Reason, "old rules");
        Equal("bad-seed", TowerDropVerifier.Verify("xyz", TowerDropSim.RulesVersion, log, Issued, Later).Reason, "bad seed");
    }

    private static void TowerTooFast()
    {
        string seed = Seed(16);
        TowerDropRecorder bot = TowerBot(seed, 0, 0, null);
        string log = bot.Finish();
        long need = (long)(bot.Sim.EndTick - 60) * 1000 / 66;
        Equal("too-fast", TowerDropVerifier.Verify(seed, TowerDropSim.RulesVersion, log, Issued, Issued + need - 200).Reason, "fast-forwarded");
        Check(TowerDropVerifier.Verify(seed, TowerDropSim.RulesVersion, log, Issued, Issued + need + 200).Ok, "real time");
        Equal("too-long", TowerDropVerifier.Verify(seed, TowerDropSim.RulesVersion, "36001;", Issued, Later).Reason, "too long");
    }

    private static void TowerBadLogs()
    {
        string[] bad = { "", ";", "10", "10;5,", "10;5,5", "10;6,5", "10;10", "10;a", "010;", "10;05", "-1;", "10;5;6" };
        foreach (string log in bad)
        {
            Equal("bad-log", TowerDropVerifier.Verify(Seed(17), TowerDropSim.RulesVersion, log, Issued, Later).Reason, "log '" + log + "'");
        }
        StringBuilder many = new StringBuilder("9999;");
        for (int i = 0; i < 65; i++) many.Append(i == 0 ? "" : ",").Append(i * 10);
        Equal("bad-log", TowerDropVerifier.Verify(Seed(17), TowerDropSim.RulesVersion, many.ToString(), Issued, Later).Reason, "65 drops");
    }

    /// <summary>
    /// L9-12 A3: vectors the Controller's own Tower Drop replay and Uranium Rush bound must
    /// match (written to the file the Rust test reads).
    /// </summary>
    private static void ControllerVectors()
    {
        StringBuilder text = new StringBuilder();
        Random random = new Random(99);
        for (int i = 0; i < 60; i++)
        {
            string seed = Seed(9000 + i);
            TowerDropRecorder run = i % 3 == 0 ? TowerBot(seed, 0, i % 2 == 0 ? 4 : 0, null) : TowerRandom(seed, random);
            string log = run.Finish();
            ReplayVerdict v = TowerDropVerifier.Verify(seed, TowerDropSim.RulesVersion, log, Issued, Later);
            text.Append("tower ").Append(seed).Append(' ').Append(log).Append(' ').Append(v.Score).Append(' ').Append(v.Ticks).Append(' ').Append(Flags(v.Flags).Length == 0 ? "-" : Flags(v.Flags)).Append('\n');
        }
        for (int i = 0; i < 20; i++)
        {
            // L9-13 #1: steady bots below the line, and spread timing.
            string seed = Seed(9100 + i);
            TowerDropRecorder run = TowerBot(seed, 11, 0, i % 2 == 0 ? (Random)new FixedRandom(2 + i % 5) : new WholeRest(i));
            string log = run.Finish();
            ReplayVerdict v = TowerDropVerifier.Verify(seed, TowerDropSim.RulesVersion, log, Issued, Later);
            text.Append("tower ").Append(seed).Append(' ').Append(log).Append(' ').Append(v.Score).Append(' ').Append(v.Ticks).Append(' ').Append(Flags(v.Flags).Length == 0 ? "-" : Flags(v.Flags)).Append('\n');
        }
        for (int i = 0; i < 30; i++)
        {
            string seed = Seed(9500 + i);
            text.Append("rush ").Append(seed).Append(' ').Append(UraniumRushSim.MaxScore(seed)).Append('\n');
        }
        // L9-13 #2: whole Uranium Rush and Snake runs, replayed by the Controller.
        Random person = new Random(77);
        for (int i = 0; i < 24; i++)
        {
            string seed = Seed(9600 + i);
            UraniumRushRecorder run = i % 3 == 0 ? RushBot(seed) : i % 3 == 1 ? RushChase(seed, 15) : RushRandom(seed, person);
            string log = run.Finish();
            ReplayVerdict v = UraniumRushVerifier.Verify(seed, UraniumRushSim.RulesVersion, log, Issued, Later);
            Check(v.Ok, "rush vector " + i + ": " + v.Reason);
            text.Append("rushrun ").Append(seed).Append(' ').Append(log).Append(' ').Append(v.Score).Append(' ').Append(v.Ticks).Append(' ').Append(Flags(v.Flags).Length == 0 ? "-" : Flags(v.Flags)).Append(' ').Append(UraniumRushVerifier.ReferenceCatch(seed)).Append('\n');
        }
        for (int i = 0; i < 12; i++)
        {
            string seed = Seed(9700 + i);
            int foods;
            SnakeVerdict v;
            string log = SnakeBot(seed, i % 2 == 0 ? 0 : 15, out foods, out v);
            Check(v.Ok, "snake vector " + i + ": " + v.Reason);
            text.Append("snake ").Append(seed).Append(' ').Append(log).Append(' ').Append(v.Score).Append(' ').Append(v.Ticks).Append(' ').Append(Flags(v.Flags).Length == 0 ? "-" : Flags(v.Flags)).Append('\n');
        }
        string path = Environment.GetEnvironmentVariable("HEIMDALL_ARCADE_VECTORS");
        if (!string.IsNullOrEmpty(path)) System.IO.File.WriteAllText(path, text.ToString());
        Check(text.Length > 0, "vectors");
    }
    // ---------------------------------------------------------------- uranium rush

    /// <summary>A person-like player: changes speed every so often, sometimes chasing an item.</summary>
    private static UraniumRushRecorder RushRandom(string seed, Random random)
    {
        UraniumRushRecorder recorder = new UraniumRushRecorder(seed);
        int wait = 0;
        while (!recorder.Sim.Ended)
        {
            if (wait-- <= 0)
            {
                recorder.SetVelocity(random.Next(-24, 25));
                wait = random.Next(0, 40);
            }
            recorder.Tick();
        }
        return recorder;
    }

    /// <summary>A bot with the whole board in view: always under the lowest uranium, at full speed.</summary>
    private static UraniumRushRecorder RushBot(string seed)
    {
        UraniumRushRecorder recorder = new UraniumRushRecorder(seed);
        while (!recorder.Sim.Ended)
        {
            UraniumRushSim sim = recorder.Sim;
            RushItem target = null;
            for (int i = 0; i < sim.ItemCount; i++)
            {
                RushItem item = sim.ItemAt(i);
                if (item.Kind == RushItemKind.Stone || item.Y16 > (UraniumRushSim.FieldHeight - 25) * 16) continue;
                if (target == null || item.Y16 > target.Y16) target = item;
            }
            int goal = target == null ? sim.Collector16 : target.X16;
            int delta = (goal - sim.Collector16) / 16;
            recorder.SetVelocity(Math.Max(-24, Math.Min(24, delta)));
            recorder.Tick();
        }
        return recorder;
    }

    /// <summary>The verifier's reference bot, through the recorder, reacting <paramref name="delay"/> ticks late.</summary>
    private static UraniumRushRecorder RushChase(string seed, int delay)
    {
        UraniumRushRecorder recorder = new UraniumRushRecorder(seed);
        Queue<int> seen = new Queue<int>();
        while (!recorder.Sim.Ended)
        {
            seen.Enqueue(UraniumRushVerifier.ChaseSpeed(recorder.Sim));
            recorder.SetVelocity(seen.Count > delay ? seen.Dequeue() : 0);
            recorder.Tick();
        }
        return recorder;
    }
    private static void RushReplayEqualsClient()
    {
        Random random = new Random(1601);
        for (int i = 0; i < 1000; i++)
        {
            string seed = Seed(i);
            UraniumRushRecorder recorder = RushRandom(seed, random);
            string log = recorder.Finish();
            ReplayVerdict verdict = UraniumRushVerifier.Verify(seed, UraniumRushSim.RulesVersion, log, Issued, Later);
            Check(verdict.Ok, "run " + i + " refused: " + verdict.Reason);
            Equal(recorder.Sim.Score, verdict.Score, "run " + i + " score");
            Equal(UraniumRushSim.ShiftTicks, verdict.Ticks, "run " + i + " ticks");
            Check(log.Length <= UraniumRushLog.MaxTextLength, "run " + i + " log size");
        }
    }

    private static void RushShiftEnds()
    {
        UraniumRushRecorder recorder = new UraniumRushRecorder(Seed(3));
        while (!recorder.Sim.Ended) recorder.Tick();
        Equal(3600, recorder.Sim.EndTick, "end tick");
        Equal("3600;", recorder.Finish(), "no input log");
        Equal("not-ended", UraniumRushVerifier.Verify(Seed(3), UraniumRushSim.RulesVersion, "3599;", Issued, Later).Reason, "cut short");
        Equal("too-long", UraniumRushVerifier.Verify(Seed(3), UraniumRushSim.RulesVersion, "3601;", Issued, Later).Reason, "extended");
        Check(UraniumRushVerifier.Verify(Seed(3), UraniumRushSim.RulesVersion, "3600;", Issued, Later).Ok, "idle shift verifies");
    }

    private static void RushDeterminism()
    {
        UraniumRushRecorder a = RushBot(Seed(9));
        UraniumRushRecorder b = RushBot(Seed(9));
        Equal(a.Finish(), b.Finish(), "same seed, same bot, same log");
        Equal(a.Sim.Score, b.Sim.Score, "same score");
        Equal(a.Sim.UraniumSpawned, b.Sim.UraniumSpawned, "same items");
        UraniumRushRecorder c = RushBot(Seed(10));
        Check(c.Sim.UraniumSpawned != a.Sim.UraniumSpawned || c.Sim.Score != a.Sim.Score || c.Finish() != a.Finish(), "another seed differs");
    }

    private static void RushCollectorClamp()
    {
        UraniumRushSim sim = new UraniumRushSim(Seed(4));
        sim.SetVelocity(-24);
        for (int i = 0; i < 100; i++) sim.Tick();
        Equal(UraniumRushSim.BaseWidth * 16 / 2, sim.Collector16, "left edge");
        sim.SetVelocity(24);
        for (int i = 0; i < 100; i++) sim.Tick();
        Check(sim.Collector16 <= (512 - sim.CollectorWidth / 2) * 16 && sim.Collector16 >= (512 - UraniumRushSim.WideWidth / 2) * 16, "right edge " + sim.Collector16);
    }

    private static void RushScoring()
    {
        for (int s = 0; s < 40; s++)
        {
            UraniumRushRecorder bot = RushBot(Seed(100 + s));
            UraniumRushSim sim = bot.Sim;
            Check(sim.Score >= 0, "score never negative");
            Check(sim.Score <= sim.UraniumCaught + 2 * sim.BatteriesCaught, "score bounded by catches");
            Check(sim.Score >= sim.UraniumCaught + 2 * sim.BatteriesCaught - 2 * sim.StonesCaught, "a stone costs at most 2");
            Check(sim.UraniumSpawned >= sim.UraniumCaught + sim.UraniumMissed, "every uranium counted once");
        }
    }

    private static void RushSpeedCap()
    {
        UraniumRushRecorder recorder = new UraniumRushRecorder(Seed(5));
        Check(!recorder.SetVelocity(25) && !recorder.SetVelocity(-25), "speeds past 24 refused");
        Check(recorder.SetVelocity(-24) && recorder.SetVelocity(24), "24 either way accepted");
        Equal(1, recorder.Log.Count, "same tick: one entry");
        Equal("bad-log", UraniumRushVerifier.Verify(Seed(5), UraniumRushSim.RulesVersion, "3600;5=25", Issued, Later).Reason, "25 in a log");
    }

    private static void RushForged()
    {
        string seed = Seed(6);
        UraniumRushRecorder bot = RushBot(seed);
        string log = bot.Finish();
        ReplayVerdict own = UraniumRushVerifier.Verify(seed, UraniumRushSim.RulesVersion, log, Issued, Later);
        Check(own.Ok && own.Score == bot.Sim.Score, "honest run verifies");
        ReplayVerdict other = UraniumRushVerifier.Verify(Seed(7), UraniumRushSim.RulesVersion, log, Issued, Later);
        Check(other.Ok && other.Score != bot.Sim.Score, "the same inputs on another seed score that seed's run, not the claim");
        long need = (long)(3600 - 60) * 1000 / 66;
        Equal("too-fast", UraniumRushVerifier.Verify(seed, UraniumRushSim.RulesVersion, log, Issued, Issued + need - 200).Reason, "fast-forwarded");
        Equal("bad-seed", UraniumRushVerifier.Verify("xyz", UraniumRushSim.RulesVersion, log, Issued, Later).Reason, "bad seed");
        Equal("rules-version", UraniumRushVerifier.Verify(seed, "uranium-rush/0", log, Issued, Later).Reason, "old rules");
    }

    private static void RushBadLogs()
    {
        string[] bad = { "", "3600", "3600;5", "3600;5=", "3600;5=-0", "3600;5=1,5=2", "3600;6=1,5=2", "3600;3600=1", "3600;5=+1", "3600;5=01", "3600;5=1,", "3600;5=1;" };
        foreach (string log in bad)
        {
            Equal("bad-log", UraniumRushVerifier.Verify(Seed(8), UraniumRushSim.RulesVersion, log, Issued, Later).Reason, "log '" + log + "'");
        }
    }

    private static void RushPerfectFlag()
    {
        // The instant bot (the verifier's own reference) is flagged on every shift.
        for (int s = 0; s < 20; s++)
        {
            string seed = Seed(200 + s);
            UraniumRushRecorder bot = RushChase(seed, 0);
            ReplayVerdict verdict = UraniumRushVerifier.Verify(seed, UraniumRushSim.RulesVersion, bot.Finish(), Issued, Later);
            Check(verdict.Ok, "bot verifies: " + verdict.Reason);
            Equal(UraniumRushVerifier.ReferenceCatch(seed), bot.Sim.UraniumCaught, "bot seed " + s + " is the reference");
            Equal("perfect-play", Flags(verdict.Flags), "bot seed " + s);
        }
        // The same aim with a person's reaction time (250 ms = 15 ticks) is never flagged.
        for (int s = 0; s < 40; s++)
        {
            string seed = Seed(300 + s);
            ReplayVerdict verdict = UraniumRushVerifier.Verify(seed, UraniumRushSim.RulesVersion, RushChase(seed, 15).Finish(), Issued, Later);
            Check(verdict.Ok, "delayed run verifies: " + verdict.Reason);
            Equal(string.Empty, Flags(verdict.Flags), "250 ms player, seed " + s);
        }        Random random = new Random(5);
        for (int i = 0; i < 200; i++)
        {
            string seed = Seed(400 + i);
            ReplayVerdict verdict = UraniumRushVerifier.Verify(seed, UraniumRushSim.RulesVersion, RushRandom(seed, random).Finish(), Issued, Later);
            Equal(string.Empty, Flags(verdict.Flags), "ordinary run " + i);
        }
    }

    // ---------------------------------------------------------------- flags

    private static void FlagsEveryTick()
    {
        List<int> ticks = new List<int>();
        for (int t = 0; t < 18000; t++) if (t % 20 != 0) ticks.Add(t);
        Check(ReplayFlags.InputsOnEveryTick(ticks), "95 % of 18,000 ticks");
        ticks.Clear();
        for (int t = 0; t < 18000; t++) if (t % 10 != 0) ticks.Add(t);
        Check(!ReplayFlags.InputsOnEveryTick(ticks), "90 % is not flagged");
        ticks.Clear();
        for (int t = 0; t < 17000; t++) ticks.Add(t);
        Check(!ReplayFlags.InputsOnEveryTick(ticks), "under 5 minutes of inputs (16,150 needed) is not flagged");
        ticks.Clear();
        for (int t = 0; t < 40000; t++) if (t >= 20000 && t < 37200) ticks.Add(t);
        Check(ReplayFlags.InputsOnEveryTick(ticks), "a late 17,200-tick burst inside one window");
    }

    private static void FlagsFastReactions()
    {
        List<int> reactions = new List<int>();
        for (int i = 0; i < 19; i++) reactions.Add(2);
        Check(!ReplayFlags.ReactsTooFast(reactions), "19 samples are too few");
        reactions.Add(2);
        Check(ReplayFlags.ReactsTooFast(reactions), "20 fast samples");
        for (int i = 0; i < 21; i++) reactions.Add(30);
        Check(!ReplayFlags.ReactsTooFast(reactions), "median of 41 is 30 ticks");
        reactions.Clear();
        for (int i = 0; i < 30; i++) reactions.Add(9);
        Check(!ReplayFlags.ReactsTooFast(reactions), "150 ms is human");
    }

    /// <summary>Snake played by a bot that turns toward new food on the very next tick when it can.</summary>
    private static string SnakeBot(string seed, int delay, out int foods, out SnakeVerdict verdict)
    {
        SnakeRecorder recorder = new SnakeRecorder(seed);
        int lastSpawns = recorder.Sim.FoodSpawns;
        int seenAt = 0;
        while (!recorder.Sim.Ended)
        {
            SnakeSim sim = recorder.Sim;
            if (sim.TickCount > 20000)
            {
                // Long enough: stop steering, so the run ends at a wall.
                recorder.Tick();
                continue;
            }
            if (sim.FoodSpawns != lastSpawns)
            {
                lastSpawns = sim.FoodSpawns;
                seenAt = sim.TickCount;
            }
            if (sim.TickCount - seenAt >= delay)
            {
                char best = Choose(sim);
                if (best != sim.PendingHeading) recorder.Input(best);
            }
            recorder.Tick();
        }
        foods = recorder.Sim.Score / SnakeSim.PointsPerFood;
        string log = recorder.Finish();
        verdict = SnakeVerifier.Verify(seed, SnakeSim.RulesVersion, log, Issued, Later);
        return log;
    }

    /// <summary>The safe direction (no wall, no body next step, room to move) closest to the food.</summary>
    private static char Choose(SnakeSim sim)
    {
        char[] dirs = { 'U', 'D', 'L', 'R' };
        char best = sim.Heading;
        int bestScore = int.MinValue;
        foreach (char d in dirs)
        {
            int dx = d == 'L' ? -1 : d == 'R' ? 1 : 0;
            int dy = d == 'U' ? -1 : d == 'D' ? 1 : 0;
            if (d == Opposite(sim.Heading)) continue;
            int nx = sim.HeadX + dx, ny = sim.HeadY + dy;
            if (nx < 0 || ny < 0 || nx >= SnakeSim.Width || ny >= SnakeSim.Height) continue;
            if (sim.IsBody(nx, ny)) continue;
            int room = Room(sim, nx, ny);
            if (room < sim.Length) continue;
            int distance = Math.Abs(nx - sim.FoodX) + Math.Abs(ny - sim.FoodY);
            int score = -distance * 4 + Math.Min(room, 60);
            if (score > bestScore)
            {
                bestScore = score;
                best = d;
            }
        }
        return best;
    }

    private static char Opposite(char d)
    {
        return d == 'U' ? 'D' : d == 'D' ? 'U' : d == 'L' ? 'R' : 'L';
    }

    /// <summary>Free cells reachable from (x, y).</summary>
    private static int Room(SnakeSim sim, int x, int y)
    {
        bool[] seen = new bool[SnakeSim.Width * SnakeSim.Height];
        Queue<int> queue = new Queue<int>();
        queue.Enqueue(y * SnakeSim.Width + x);
        seen[y * SnakeSim.Width + x] = true;
        int count = 0;
        while (queue.Count > 0)
        {
            int c = queue.Dequeue();
            count++;
            int cx = c % SnakeSim.Width, cy = c / SnakeSim.Width;
            int[] nx = { cx - 1, cx + 1, cx, cx };
            int[] ny = { cy, cy, cy - 1, cy + 1 };
            for (int k = 0; k < 4; k++)
            {
                if (nx[k] < 0 || ny[k] < 0 || nx[k] >= SnakeSim.Width || ny[k] >= SnakeSim.Height) continue;
                int n = ny[k] * SnakeSim.Width + nx[k];
                if (seen[n] || sim.IsBody(nx[k], ny[k])) continue;
                seen[n] = true;
                queue.Enqueue(n);
            }
        }
        return count;
    }

    private static void SnakeBotFlagged()
    {
        int flagged = 0, long_ = 0;
        for (int s = 0; s < 30; s++)
        {
            int foods;
            SnakeVerdict verdict;
            SnakeBot(Seed(500 + s), 0, out foods, out verdict);
            Check(verdict.Ok, "bot run verifies: " + verdict.Reason);
            if (foods >= 25)
            {
                long_++;
                if (Array.IndexOf(verdict.Flags, "fast-reactions") >= 0) flagged++;
            }
        }
        Check(long_ > 0, "the bot ate 25 foods at least once");
        Check(flagged * 2 >= long_, "instant reactions flagged on most long bot runs: " + flagged + " of " + long_);
    }

    private static void SnakeSlowNotFlagged()
    {
        for (int s = 0; s < 30; s++)
        {
            int foods;
            SnakeVerdict verdict;
            SnakeBot(Seed(700 + s), 15, out foods, out verdict);
            Check(verdict.Ok, "slow run verifies: " + verdict.Reason);
            Check(Array.IndexOf(verdict.Flags, "fast-reactions") < 0, "a 250 ms player is not flagged (seed " + s + ", foods " + foods + ")");
        }
    }
}

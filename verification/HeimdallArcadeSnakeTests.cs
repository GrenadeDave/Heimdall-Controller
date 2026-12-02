using System;
using System.Collections.Generic;
using System.Reflection;
using System.Text;
using Heimdall.Native.Arcade;

// Offline proof for the shared Snake simulation (heimdall/src/Heimdall.Native.Arcade/SnakeSim.cs,
// ARCADE-DESIGN.md §4.3 and §8.1 #14): the node's replay equals the client's result on 1,000
// recorded runs, forged logs are refused or score only what the replay scores, fast-forwarded
// runs are refused, and the rules hold. Compiled with the framework csc /langversion:5.

internal static class HeimdallArcadeSnakeTests
{
    private static int passed;
    private static int failed;

    private static int Main(string[] args)
    {
        Run("replay-equals-client-1000-runs", ReplayEqualsClient);
        Run("forged-reversal-at-start", ForgedReversalAtStart);
        Run("forged-reversal-mid-run", ForgedReversalMidRun);
        Run("forged-end-tick-cut-short", ForgedEndCut);
        Run("forged-end-tick-extended", ForgedEndExtended);
        Run("no-claimed-score-parameter", NoClaimedScoreParameter);
        Run("tampered-direction-scores-replay-only", TamperedDirection);
        Run("doctored-log-gets-replay-score", DoctoredLog);
        Run("fast-forward-refused", FastForward);
        Run("too-fast-boundary", TooFastBoundary);
        Run("too-long-refused", TooLong);
        Run("food-never-on-body", FoodNeverOnBody);
        Run("wall-death", WallDeath);
        Run("self-death-into-tail-cell", SelfDeathIntoTail);
        Run("reversal-refused", ReversalRefused);
        Run("last-accepted-input-wins", LastInputWins);
        Run("six-steps-per-second", SixStepsPerSecond);
        Run("encode-decode-round-trip", RoundTrip);
        Run("rules-version-mismatch", RulesVersionMismatch);
        Run("bad-log-cases", BadLogCases);
        Run("bad-seed-refused", BadSeed);
        Run("zero-seed-runs", ZeroSeed);
        Run("determinism", Determinism);
        Run("rng-bounded-draw", RngBoundedDraw);

        Console.WriteLine("snake-tests passed=" + passed + " failed=" + failed);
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

    // ---------------------------------------------------------------- recorded runs

    private sealed class RecordedRun
    {
        public string Seed;
        public string Log;
        public int Score;
        public int EndTick;
        public bool Won;
        public bool Dead;
        public int MaxLength;
        public int Spawns;
        public string BodyViolation;
    }

    private static List<RecordedRun> recorded;

    private static string RandomSeed(Random random)
    {
        byte[] bytes = new byte[32];
        random.NextBytes(bytes);
        StringBuilder text = new StringBuilder(64);
        for (int i = 0; i < bytes.Length; i++) text.Append(bytes[i].ToString("x2"));
        return text.ToString();
    }

    private static string SeedFromInt(int i)
    {
        return i.ToString("x8") + new string('a', 56);
    }

    private static bool Safe(SnakeSim sim, char dir)
    {
        int x = sim.HeadX, y = sim.HeadY;
        if (dir == 'U') y--; else if (dir == 'D') y++; else if (dir == 'L') x--; else x++;
        if (x < 0 || y < 0 || x >= SnakeSim.Width || y >= SnakeSim.Height) return false;
        return !sim.IsBody(x, y);
    }

    /// <summary>A bot: on some ticks steers toward the food (safely if it can), rarely turns at random.</summary>
    private static RecordedRun RecordOne(Random random)
    {
        RecordedRun run = new RecordedRun();
        run.Seed = RandomSeed(random);
        SnakeRecorder recorder = new SnakeRecorder(run.Seed);
        SnakeSim sim = recorder.Sim;
        char[] all = { 'U', 'D', 'L', 'R' };
        int lastSpawns = sim.FoodSpawns;
        run.MaxLength = sim.Length;
        CheckFood(sim, run);
        while (!sim.Ended && sim.TickCount < SnakeSim.MaxTicks)
        {
            double roll = random.NextDouble();
            if (roll < 0.002)
            {
                recorder.Input(all[random.Next(4)]);
            }
            else if (roll < 0.25)
            {
                List<char> wanted = new List<char>();
                if (sim.FoodX > sim.HeadX) wanted.Add('R');
                if (sim.FoodX < sim.HeadX) wanted.Add('L');
                if (sim.FoodY > sim.HeadY) wanted.Add('D');
                if (sim.FoodY < sim.HeadY) wanted.Add('U');
                char chosen = '\0';
                foreach (char c in wanted)
                {
                    if (Safe(sim, c) && c != OppositeOf(sim.Heading)) { chosen = c; break; }
                }
                if (chosen == '\0' && !Safe(sim, sim.Heading))
                {
                    foreach (char c in all)
                    {
                        if (c != OppositeOf(sim.Heading) && Safe(sim, c)) { chosen = c; break; }
                    }
                }
                if (chosen != '\0' && chosen != sim.Heading) recorder.Input(chosen);
            }
            recorder.Tick();
            if (sim.FoodSpawns != lastSpawns)
            {
                lastSpawns = sim.FoodSpawns;
                CheckFood(sim, run);
            }
            if (sim.Length > run.MaxLength) run.MaxLength = sim.Length;
        }
        run.Log = recorder.Finish();
        run.Score = sim.Score;
        run.EndTick = sim.EndTick;
        run.Won = sim.Won;
        run.Dead = sim.Dead;
        run.Spawns = sim.FoodSpawns;
        return run;
    }

    private static void CheckFood(SnakeSim sim, RecordedRun run)
    {
        if (sim.Won || run.BodyViolation != null) return;
        if (sim.FoodX < 0 || sim.IsBody(sim.FoodX, sim.FoodY))
        {
            run.BodyViolation = "food at (" + sim.FoodX + "," + sim.FoodY + ") tick " + sim.TickCount;
        }
    }

    private static char OppositeOf(char d)
    {
        switch (d)
        {
            case 'U': return 'D';
            case 'D': return 'U';
            case 'L': return 'R';
            default: return 'L';
        }
    }

    private static List<RecordedRun> Recorded()
    {
        if (recorded != null) return recorded;
        Random random = new Random(20261130);
        recorded = new List<RecordedRun>();
        for (int i = 0; i < 1000; i++) recorded.Add(RecordOne(random));
        return recorded;
    }

    private static SnakeVerdict VerifyRelaxed(string seed, string log)
    {
        // Plenty of wall-clock time: issued an hour before now.
        return SnakeVerifier.Verify(seed, SnakeSim.RulesVersion, log, 0, 3600L * 1000);
    }

    // ---------------------------------------------------------------- anti-cheat

    private static void ReplayEqualsClient()
    {
        List<RecordedRun> runs = Recorded();
        int ate = 0, maxScore = 0, totalInputs = 0, longest = 0;
        foreach (RecordedRun run in runs)
        {
            Check(run.Dead || run.Won, "run did not end before MaxTicks, seed " + run.Seed);
            SnakeVerdict v = VerifyRelaxed(run.Seed, run.Log);
            Check(v.Ok, "verifier refused a recorded run: " + v.Reason + " seed " + run.Seed);
            Equal(run.Score, v.Score, "score seed " + run.Seed);
            Equal(run.EndTick, v.Ticks, "ticks seed " + run.Seed);
            Equal(run.Won, v.Won, "won seed " + run.Seed);
            if (run.Score > 0) ate++;
            if (run.Score > maxScore) maxScore = run.Score;
            if (run.EndTick > longest) longest = run.EndTick;
            SnakeLog log;
            SnakeLog.TryDecode(run.Log, out log);
            totalInputs += log.Count;
        }
        Check(ate >= 500, "too few runs ate food: " + ate);
        Console.WriteLine("  runs=1000 ate=" + ate + " maxScore=" + maxScore + " longestTicks=" + longest +
                          " inputs=" + totalInputs);
    }

    private static string WithEntry(SnakeLog log, int tick, char dir)
    {
        SnakeLog copy = new SnakeLog();
        copy.EndTick = log.EndTick;
        bool inserted = false;
        for (int i = 0; i < log.Count; i++)
        {
            if (!inserted && log.TickAt(i) > tick) { copy.Add(tick, dir); inserted = true; }
            copy.Add(log.TickAt(i), log.DirAt(i));
        }
        if (!inserted) copy.Add(tick, dir);
        return copy.Encode();
    }

    private static void ForgedReversalAtStart()
    {
        RecordedRun run = Recorded()[0];
        SnakeLog log;
        Check(SnakeLog.TryDecode(run.Log, out log), "decode");
        SnakeVerdict v = VerifyRelaxed(run.Seed, WithEntry(log, 0, 'L'));
        Check(!v.Ok, "reversal at tick 0 verified");
        Equal("illegal-input", v.Reason, "reason");
        Equal(0, v.Score, "refused score");
    }

    private static void ForgedReversalMidRun()
    {
        Random random = new Random(7);
        int tried = 0;
        foreach (RecordedRun run in Recorded())
        {
            if (run.EndTick < 50) continue;
            SnakeLog log;
            SnakeLog.TryDecode(run.Log, out log);
            int t = 1 + random.Next(run.EndTick - 1);
            SnakeSim sim = Replay(run.Seed, log, t);
            // Inputs at tick t judge against the heading at tick t; entries already at t do not change it.
            char reversal = OppositeOf(sim.Heading);
            SnakeVerdict v = VerifyRelaxed(run.Seed, WithEntry(log, t, reversal));
            Check(!v.Ok && v.Reason == "illegal-input", "reversal at tick " + t + " gave " + v.Reason + " seed " + run.Seed);
            if (++tried == 200) break;
        }
        Equal(200, tried, "runs tried");
    }

    /// <summary>Replay a log as the node does, stopping when TickCount reaches <paramref name="until"/>.</summary>
    private static SnakeSim Replay(string seed, SnakeLog log, int until)
    {
        SnakeSim sim = new SnakeSim(seed);
        int next = 0;
        while (sim.TickCount < until && !sim.Ended)
        {
            while (next < log.Count && log.TickAt(next) == sim.TickCount) sim.Input(log.DirAt(next++));
            sim.Tick();
        }
        return sim;
    }

    private static string WithEnd(SnakeLog log, int end)
    {
        SnakeLog copy = new SnakeLog();
        copy.EndTick = end;
        for (int i = 0; i < log.Count; i++) copy.Add(log.TickAt(i), log.DirAt(i));
        return copy.Encode();
    }

    private static void ForgedEndCut()
    {
        int tried = 0;
        foreach (RecordedRun run in Recorded())
        {
            SnakeLog log;
            SnakeLog.TryDecode(run.Log, out log);
            int last = log.Count == 0 ? -1 : log.TickAt(log.Count - 1);
            int cut = run.EndTick - 1;
            if (last >= cut) continue;
            SnakeVerdict v = VerifyRelaxed(run.Seed, WithEnd(log, cut));
            Check(!v.Ok && v.Reason == "not-ended", "end-1 gave " + v.Reason);
            int half = Math.Max(last + 1, run.EndTick / 2);
            v = VerifyRelaxed(run.Seed, WithEnd(log, half));
            Check(!v.Ok && v.Reason == "not-ended", "end/2 gave " + v.Reason);
            tried++;
        }
        Check(tried > 500, "too few runs tried: " + tried);
    }

    private static void ForgedEndExtended()
    {
        foreach (RecordedRun run in Recorded())
        {
            SnakeLog log;
            SnakeLog.TryDecode(run.Log, out log);
            SnakeVerdict v = VerifyRelaxed(run.Seed, WithEnd(log, run.EndTick + 1));
            Check(!v.Ok && v.Reason == "not-ended", "end+1 gave " + v.Reason);
            v = VerifyRelaxed(run.Seed, WithEnd(log, run.EndTick + 600));
            Check(!v.Ok && v.Reason == "not-ended", "end+600 gave " + v.Reason);
        }
    }

    private static void NoClaimedScoreParameter()
    {
        MethodInfo verify = typeof(SnakeVerifier).GetMethod("Verify");
        Check(verify != null, "Verify not found");
        ParameterInfo[] ps = verify.GetParameters();
        Equal(5, ps.Length, "parameter count");
        foreach (ParameterInfo p in ps)
        {
            Check(p.Name.ToLowerInvariant().IndexOf("score") < 0, "Verify takes a score: " + p.Name);
        }
        Equal(2, typeof(SnakeVerifier).GetMethods(BindingFlags.Public | BindingFlags.Static | BindingFlags.DeclaredOnly).Length,
              "public static methods (Verify and AllowedTicks only)");
        // A score appended to the log text is not part of the format.
        RecordedRun run = Recorded()[1];
        SnakeVerdict v = VerifyRelaxed(run.Seed, run.Log + ";score=99999");
        Check(!v.Ok && v.Reason == "bad-log", "log with a score suffix gave " + v.Reason);
    }

    private static void TamperedDirection()
    {
        Random random = new Random(99);
        int ok = 0, refused = 0;
        char[] all = { 'U', 'D', 'L', 'R' };
        foreach (RecordedRun run in Recorded())
        {
            SnakeLog log;
            SnakeLog.TryDecode(run.Log, out log);
            if (log.Count == 0) continue;
            int at = random.Next(log.Count);
            char d = log.DirAt(at);
            while (d == log.DirAt(at)) d = all[random.Next(4)];
            SnakeLog forged = new SnakeLog();
            forged.EndTick = log.EndTick;
            for (int i = 0; i < log.Count; i++) forged.Add(log.TickAt(i), i == at ? d : log.DirAt(i));
            SnakeVerdict v = VerifyRelaxed(run.Seed, forged.Encode());
            if (v.Ok)
            {
                SnakeSim sim = Replay(run.Seed, forged, forged.EndTick);
                Equal(sim.Score, v.Score, "tampered score equals an independent replay");
                ok++;
            }
            else
            {
                Check(v.Reason == "illegal-input" || v.Reason == "not-ended", "tampered log reason " + v.Reason);
                Equal(0, v.Score, "refused score");
                refused++;
            }
        }
        Check(refused > 0, "no tampered log was refused");
        Console.WriteLine("  tampered ok=" + ok + " refused=" + refused);
    }

    /// <summary>
    /// A cheater who re-records a changed log end to end gets exactly what playing those inputs
    /// would have scored: the node's number is the replay's, never the client's.
    /// </summary>
    private static void DoctoredLog()
    {
        Random random = new Random(1234);
        int differ = 0, n = 0;
        char[] all = { 'U', 'D', 'L', 'R' };
        foreach (RecordedRun run in Recorded())
        {
            SnakeLog log;
            SnakeLog.TryDecode(run.Log, out log);
            if (log.Count < 3) continue;
            int at = random.Next(log.Count);
            SnakeRecorder recorder = new SnakeRecorder(run.Seed);
            int next = 0;
            while (!recorder.Sim.Ended && recorder.Sim.TickCount < SnakeSim.MaxTicks)
            {
                while (next < log.Count && log.TickAt(next) == recorder.Sim.TickCount)
                {
                    recorder.Input(next == at ? all[random.Next(4)] : log.DirAt(next));
                    next++;
                }
                recorder.Tick();
            }
            if (!recorder.Sim.Ended) continue;
            string doctored = recorder.Finish();
            SnakeVerdict v = VerifyRelaxed(run.Seed, doctored);
            Check(v.Ok, "re-recorded doctored log refused: " + v.Reason);
            Equal(recorder.Sim.Score, v.Score, "doctored score");
            Equal(recorder.Sim.EndTick, v.Ticks, "doctored ticks");
            if (v.Score != run.Score) differ++;
            n++;
        }
        Check(n > 500, "too few doctored runs: " + n);
        Console.WriteLine("  doctored runs=" + n + " scoreChanged=" + differ);
    }

    private static RecordedRun LongRun(int minTicks)
    {
        foreach (RecordedRun run in Recorded())
        {
            if (run.EndTick >= minTicks) return run;
        }
        throw new TestFailure("no recorded run of " + minTicks + " ticks");
    }

    private static void FastForward()
    {
        RecordedRun run = LongRun(1200);
        long durationMs = (long)run.EndTick * 1000 / 60;
        SnakeVerdict v = SnakeVerifier.Verify(run.Seed, SnakeSim.RulesVersion, run.Log, 5000, 5000 + durationMs / 4);
        Check(!v.Ok && v.Reason == "too-fast", "quarter time gave " + v.Reason);
        v = SnakeVerifier.Verify(run.Seed, SnakeSim.RulesVersion, run.Log, 5000, 5000);
        Check(!v.Ok && v.Reason == "too-fast", "zero time gave " + v.Reason);
        v = SnakeVerifier.Verify(run.Seed, SnakeSim.RulesVersion, run.Log, 5000, 4000);
        Check(!v.Ok && v.Reason == "too-fast", "clock going backwards gave " + v.Reason);
        v = SnakeVerifier.Verify(run.Seed, SnakeSim.RulesVersion, run.Log, 5000, 5000 + durationMs + 500);
        Check(v.Ok, "real time gave " + v.Reason);
        Equal(run.Score, v.Score, "score");
    }

    private static void TooFastBoundary()
    {
        RecordedRun run = LongRun(600);
        long need = ((long)(run.EndTick - 60) * 1000 + 65) / 66;
        Check(SnakeVerifier.AllowedTicks(0, need) >= run.EndTick, "allowed at the boundary");
        Check(SnakeVerifier.AllowedTicks(0, need - 1) < run.EndTick, "allowed one ms early");
        SnakeVerdict v = SnakeVerifier.Verify(run.Seed, SnakeSim.RulesVersion, run.Log, 1000, 1000 + need);
        Check(v.Ok, "at the boundary gave " + v.Reason);
        v = SnakeVerifier.Verify(run.Seed, SnakeSim.RulesVersion, run.Log, 1000, 1000 + need - 1);
        Check(!v.Ok && v.Reason == "too-fast", "one ms early gave " + v.Reason);
        Equal(60L, SnakeVerifier.AllowedTicks(0, 0), "grace ticks");
        Equal(126L, SnakeVerifier.AllowedTicks(0, 1000), "one second");
    }

    private static void TooLong()
    {
        RecordedRun run = Recorded()[2];
        SnakeVerdict v = SnakeVerifier.Verify(run.Seed, SnakeSim.RulesVersion, (SnakeSim.MaxTicks + 1) + ";", 0, 100000000);
        Check(!v.Ok && v.Reason == "too-long", "MaxTicks+1 gave " + v.Reason);
        v = SnakeVerifier.Verify(run.Seed, SnakeSim.RulesVersion, SnakeSim.MaxTicks + ";", 0, 100000000);
        Check(!v.Ok && v.Reason == "not-ended", "MaxTicks with no inputs gave " + v.Reason);
    }

    // ---------------------------------------------------------------- rules

    private static void FoodNeverOnBody()
    {
        int spawns = 0;
        foreach (RecordedRun run in Recorded())
        {
            Check(run.BodyViolation == null, run.BodyViolation + " seed " + run.Seed);
            spawns += run.Spawns;
        }
        Check(spawns > 3000, "too few spawns checked: " + spawns);
        Console.WriteLine("  spawns checked=" + spawns);
    }

    private static void WallDeath()
    {
        SnakeSim sim = new SnakeSim(SeedFromInt(42));
        while (!sim.Ended) sim.Tick();
        Check(sim.Dead && !sim.Won, "not dead");
        Equal(150, sim.EndTick, "end tick (15 steps right from x=5 leaves the board)");
        Equal(150, sim.TickCount, "tick count stops");
        Equal(19, sim.HeadX, "head x");
        Equal(10, sim.HeadY, "head y");
        sim.Tick();
        Equal(150, sim.TickCount, "tick after death is a no-op");
        Check(!sim.Input('U'), "input after death accepted");
    }

    private static void SelfDeathIntoTail()
    {
        for (int i = 0; i < 400000; i++)
        {
            string seed = SeedFromInt(i);
            SnakeSim sim = new SnakeSim(seed);
            if (sim.FoodX != 6 || sim.FoodY != 10) continue;
            for (int t = 0; t < 10; t++) sim.Tick();
            if (sim.Length != 4) throw new TestFailure("did not eat the food in front");
            Check(sim.Input('D'), "D refused");
            for (int t = 0; t < 10; t++) sim.Tick();
            Check(sim.Input('L'), "L refused");
            for (int t = 0; t < 10; t++) sim.Tick();
            if (sim.Score != 10 || sim.Length != 4) continue; // ate again: the tail moved on
            Equal(5, sim.HeadX, "head x before");
            Equal(11, sim.HeadY, "head y before");
            Equal(5, sim.BodyX(3), "tail x");
            Equal(10, sim.BodyY(3), "tail y");
            Check(sim.Input('U'), "U refused");
            for (int t = 0; t < 10; t++) sim.Tick();
            Check(sim.Dead, "moving into the tail cell did not kill (seed " + seed + ")");
            Equal(40, sim.EndTick, "end tick");
            Equal(5, sim.HeadX, "head x after (unchanged)");
            Equal(11, sim.HeadY, "head y after (unchanged)");
            return;
        }
        throw new TestFailure("no seed found with food at (6,10)");
    }

    private static void ReversalRefused()
    {
        SnakeSim sim = new SnakeSim(SeedFromInt(1));
        Check(!sim.Input('L'), "reversal L accepted while heading R");
        Check(!sim.Input('R'), "same direction R accepted");
        Check(!sim.Input('X'), "X accepted");
        Check(!sim.Input('u'), "lower-case accepted");
        Check(sim.Input('U'), "U refused");
        Check(sim.Input('D'), "D refused (judged against the heading R, not the pending U)");
        Equal('D', sim.PendingHeading, "pending");
        Equal('R', sim.Heading, "heading before the step");
        for (int t = 0; t < 10; t++) sim.Tick();
        Equal('D', sim.Heading, "heading after the step");
        Equal(5, sim.HeadX, "head x");
        Equal(11, sim.HeadY, "head y");
        Check(!sim.Input('U'), "reversal U accepted while heading D");
        Check(!sim.Input('D'), "same D accepted");
    }

    private static void LastInputWins()
    {
        SnakeSim sim = new SnakeSim(SeedFromInt(2));
        Check(sim.Input('D'), "D");
        Check(sim.Input('U'), "U");
        Check(!sim.Input('L'), "L reversal");
        for (int t = 0; t < 10; t++) sim.Tick();
        Equal(5, sim.HeadX, "head x");
        Equal(9, sim.HeadY, "head y (U won)");
        // An input given mid-step-interval waits for the next step.
        for (int t = 0; t < 5; t++) sim.Tick();
        Check(sim.Input('L'), "L");
        for (int t = 0; t < 4; t++) sim.Tick();
        Equal(5, sim.HeadX, "no move before tick 20");
        sim.Tick();
        Equal(20, sim.TickCount, "tick");
        Equal(4, sim.HeadX, "moved left at tick 20");
        Equal(9, sim.HeadY, "y");
    }

    private static void SixStepsPerSecond()
    {
        SnakeSim sim = new SnakeSim(SeedFromInt(3));
        Equal(60, SnakeSim.TicksPerSecond, "ticks per second");
        Equal(10, SnakeSim.TicksPerStep, "ticks per step");
        for (int t = 0; t < 9; t++) sim.Tick();
        Equal(5, sim.HeadX, "no step before tick 10");
        sim.Tick();
        Equal(6, sim.HeadX, "first step at tick 10");
        for (int t = 10; t < 60; t++) sim.Tick();
        Equal(60, sim.TickCount, "ticks");
        Equal(11, sim.HeadX, "6 cells after 60 ticks");
        Equal(10, sim.HeadY, "y");
        // Body cells trail the head one per step: (11,10), (10,10), (9,10), ... while still on row 10.
        for (int i = 0; i < sim.Length; i++)
        {
            Equal(11 - i, sim.BodyX(i), "body x " + i);
            Equal(10, sim.BodyY(i), "body y " + i);
        }
    }

    private static void RoundTrip()
    {
        SnakeLog log = new SnakeLog();
        log.EndTick = 1234;
        log.Add(0, 'U');
        log.Add(35, 'L');
        log.Add(35, 'D');
        log.Add(1233, 'R');
        string text = log.Encode();
        Equal("1234;0U,35L,35D,1233R", text, "encoded");
        SnakeLog back;
        Check(SnakeLog.TryDecode(text, out back), "decode");
        Equal(1234, back.EndTick, "end tick");
        Equal(4, back.Count, "count");
        Equal(35, back.TickAt(2), "tick 2");
        Equal('D', back.DirAt(2), "dir 2");
        Equal(text, back.Encode(), "re-encode");
        SnakeLog empty;
        Check(SnakeLog.TryDecode("150;", out empty), "empty log");
        Equal(0, empty.Count, "empty count");
        Equal("150;", empty.Encode(), "empty re-encode");
        foreach (RecordedRun run in Recorded())
        {
            SnakeLog r;
            Check(SnakeLog.TryDecode(run.Log, out r), "recorded decode");
            Equal(run.Log, r.Encode(), "recorded re-encode");
        }
        bool threw = false;
        try { log.Add(10, 'L'); } catch (ArgumentException) { threw = true; }
        Check(threw, "decreasing Add accepted");
        threw = false;
        try { log.Add(2000, 'Q'); } catch (ArgumentException) { threw = true; }
        Check(threw, "bad direction Add accepted");
    }

    private static void RulesVersionMismatch()
    {
        RecordedRun run = Recorded()[3];
        Equal("snake/1", SnakeSim.RulesVersion, "rules version");
        string[] wrong = { "snake/2", "snake/0", "", null, "SNAKE/1", "snake/1 " };
        foreach (string w in wrong)
        {
            SnakeVerdict v = SnakeVerifier.Verify(run.Seed, w, run.Log, 0, 3600000);
            Check(!v.Ok && v.Reason == "rules-version", "rules '" + w + "' gave " + v.Reason);
        }
    }

    private static void BadLogCases()
    {
        RecordedRun run = Recorded()[4];
        StringBuilder tooMany = new StringBuilder("9000;");
        for (int i = 0; i < SnakeLog.MaxEntries + 1; i++)
        {
            if (i > 0) tooMany.Append(',');
            tooMany.Append(i).Append(i % 2 == 0 ? 'U' : 'D');
        }
        // Under the 4000-entry cap but over 32 KB of text (7-digit ticks).
        StringBuilder tooLongText = new StringBuilder("9000000;");
        for (int i = 0; i < 3900; i++)
        {
            if (i > 0) tooLongText.Append(',');
            tooLongText.Append(1000000 + i).Append(i % 2 == 0 ? 'U' : 'D');
        }
        string[][] cases =
        {
            new[] { "null", null },
            new[] { "empty", "" },
            new[] { "garbage", "abc" },
            new[] { "no-semicolon", "1234" },
            new[] { "no-end-tick", ";5U" },
            new[] { "negative-end", "-5;" },
            new[] { "bad-direction", "1234;5X" },
            new[] { "lower-case-direction", "1234;5u" },
            new[] { "two-directions", "1234;5UL" },
            new[] { "missing-direction", "1234;5" },
            new[] { "missing-tick", "1234;U" },
            new[] { "decreasing", "1234;35U,20L" },
            new[] { "entry-after-end", "100;35U,120L" },
            new[] { "entry-at-end", "100;100U" },
            new[] { "trailing-comma", "1234;35U," },
            new[] { "double-comma", "1234;35U,,40L" },
            new[] { "leading-zero", "1234;035U" },
            new[] { "space", "1234; 35U" },
            new[] { "huge-number", "99999999999;" },
            new[] { "too-many-entries", tooMany.ToString() },
            new[] { "over-32kb", tooLongText.ToString() },
        };
        Check(tooLongText.Length > SnakeLog.MaxTextLength, "over-32kb case is not over 32 KB");
        foreach (string[] c in cases)
        {
            SnakeLog log;
            Check(!SnakeLog.TryDecode(c[1], out log), "decoded " + c[0]);
            SnakeVerdict v = VerifyRelaxed(run.Seed, c[1]);
            Check(!v.Ok && v.Reason == "bad-log", c[0] + " gave " + v.Reason);
        }
        // Exactly 4000 entries is still a well-formed log.
        StringBuilder max = new StringBuilder("9000;");
        for (int i = 0; i < SnakeLog.MaxEntries; i++)
        {
            if (i > 0) max.Append(',');
            max.Append(i).Append(i % 2 == 0 ? 'U' : 'D');
        }
        SnakeLog ok;
        Check(SnakeLog.TryDecode(max.ToString(), out ok), "4000 entries refused");
        Equal(4000, ok.Count, "count");
        // The recorder stops logging at the cap instead of throwing.
        SnakeRecorder recorder = new SnakeRecorder(SeedFromInt(5));
        for (int i = 0; i < SnakeLog.MaxEntries; i++) recorder.Log.Add(0, 'U');
        Check(!recorder.Input('U'), "recorder accepted input past the cap");
    }

    private static void BadSeed()
    {
        RecordedRun run = Recorded()[5];
        string[] seeds = { null, "", "abcd", run.Seed.Substring(0, 63), run.Seed + "0", "zz" + run.Seed.Substring(2) };
        foreach (string s in seeds)
        {
            SnakeVerdict v = VerifyRelaxed(s, run.Log);
            Check(!v.Ok && v.Reason == "bad-seed", "seed '" + s + "' gave " + v.Reason);
            bool threw = false;
            try { new SnakeSim(s); } catch (ArgumentException) { threw = true; }
            Check(threw, "constructor accepted seed '" + s + "'");
        }
        // Upper- and lower-case hex are the same seed.
        SnakeSim a = new SnakeSim(run.Seed.ToUpperInvariant());
        SnakeSim b = new SnakeSim(run.Seed);
        Equal(b.FoodX * 100 + b.FoodY, a.FoodX * 100 + a.FoodY, "case-insensitive seed");
    }

    private static void ZeroSeed()
    {
        string zero = new string('0', 64);
        SnakeSim sim = new SnakeSim(zero);
        Check(sim.FoodX >= 0 && !sim.IsBody(sim.FoodX, sim.FoodY), "zero seed food");
        while (!sim.Ended) sim.Tick();
        SnakeVerdict v = VerifyRelaxed(zero, sim.EndTick + ";");
        Check(v.Ok, "zero seed run gave " + v.Reason);
        // Only the first 8 bytes matter.
        SnakeSim other = new SnakeSim(new string('0', 16) + new string('f', 48));
        Equal(sim.FoodSpawns >= 1, true, "spawned");
        SnakeSim again = new SnakeSim(zero);
        Equal(again.FoodX * 100 + again.FoodY, other.FoodX * 100 + other.FoodY, "bytes 8..31 ignored");
    }

    private static string State(SnakeSim sim)
    {
        StringBuilder s = new StringBuilder();
        s.Append(sim.TickCount).Append('|').Append(sim.Score).Append('|').Append(sim.Dead).Append('|')
         .Append(sim.Won).Append('|').Append(sim.FoodX).Append(',').Append(sim.FoodY).Append('|')
         .Append(sim.Heading).Append(sim.PendingHeading).Append('|');
        for (int i = 0; i < sim.Length; i++) s.Append(sim.BodyX(i)).Append(',').Append(sim.BodyY(i)).Append(';');
        return s.ToString();
    }

    private static void Determinism()
    {
        int distinctFood = 0;
        string firstFood = null;
        for (int r = 0; r < 50; r++)
        {
            RecordedRun run = Recorded()[r];
            SnakeLog log;
            SnakeLog.TryDecode(run.Log, out log);
            SnakeSim a = new SnakeSim(run.Seed);
            SnakeSim b = new SnakeSim(run.Seed);
            int next = 0;
            while (!a.Ended)
            {
                while (next < log.Count && log.TickAt(next) == a.TickCount)
                {
                    Equal(a.Input(log.DirAt(next)), b.Input(log.DirAt(next)), "input result");
                    next++;
                }
                a.Tick();
                b.Tick();
                Equal(State(a), State(b), "state at tick " + a.TickCount);
            }
            Equal(run.EndTick, a.EndTick, "end tick");
            string food = new SnakeSim(run.Seed).FoodX + "," + new SnakeSim(run.Seed).FoodY;
            if (firstFood == null) firstFood = food; else if (food != firstFood) distinctFood++;
        }
        Check(distinctFood > 0, "different seeds always gave the same first food");
    }

    private static void RngBoundedDraw()
    {
        // The generator is internal to the shared file; this test is compiled in the same assembly.
        Type rngType = typeof(SnakeSim).Assembly.GetType("Heimdall.Native.Arcade.SnakeRng");
        Check(rngType != null, "SnakeRng type");
        object rng = Activator.CreateInstance(rngType, new object[] { 12345UL });
        MethodInfo below = rngType.GetMethod("NextBelow");
        int bound = 397;
        int[] counts = new int[bound];
        int draws = bound * 1000;
        for (int i = 0; i < draws; i++)
        {
            int v = (int)below.Invoke(rng, new object[] { bound });
            Check(v >= 0 && v < bound, "draw out of range: " + v);
            counts[v]++;
        }
        double chi = 0;
        for (int i = 0; i < bound; i++)
        {
            double d = counts[i] - 1000.0;
            chi += d * d / 1000.0;
        }
        // 396 degrees of freedom: mean 396, sd ~28; 520 is beyond 4 sd.
        Check(chi < 520, "chi-square too large: " + chi);
        Console.WriteLine("  chi2(396 df)=" + chi.ToString("0.0"));
    }
}

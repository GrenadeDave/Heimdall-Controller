using System;
using System.Collections.Generic;
using HeimdallClient.Arcade;

namespace HeimdallClient
{
    /// <summary>
    /// L7-14: one real-time run on the panel's screen (Snake, Tower Drop, Uranium
    /// Rush). It plays from the arcade's seed with the mod's copy of L8's rules and
    /// records with L8's recorder, so the log is the one the Controller replays;
    /// the server's score is the only score. Ticks follow real time at 60 per
    /// second (never faster, so a finish is never early). Engine-free, C# 5.
    /// </summary>
    public sealed class ArcadeRun
    {
        /// <summary>At most this many ticks per frame (a stalled frame catches up over a few frames).</summary>
        public const int MaxTicksPerStep = 30;
        public const int ChunkChars = 1900;

        public string Game { get; private set; }
        public string Run { get; private set; }
        public string Seed { get; private set; }
        public SnakeRecorder Snake { get; private set; }
        public TowerDropRecorder Tower { get; private set; }
        public UraniumRushRecorder Rush { get; private set; }

        private ArcadeRun()
        {
        }

        /// <summary>A run for a game this panel plays, or null (an unknown game, a bad seed, other rules).</summary>
        public static ArcadeRun Start(string game, string run, string seed, string rules)
        {
            ulong state;
            if (!SnakeRng.TryParseSeed(seed, out state) || string.IsNullOrEmpty(run))
            {
                return null;
            }

            var playing = new ArcadeRun { Game = game, Run = run, Seed = seed };
            switch (game)
            {
                case "snake":
                    if (rules != SnakeSim.RulesVersion) return null;
                    playing.Snake = new SnakeRecorder(seed);
                    return playing;
                case "tower_drop":
                    if (rules != TowerDropSim.RulesVersion) return null;
                    playing.Tower = new TowerDropRecorder(seed);
                    return playing;
                case "uranium_rush":
                    if (rules != UraniumRushSim.RulesVersion) return null;
                    playing.Rush = new UraniumRushRecorder(seed);
                    return playing;
                default:
                    return null;
            }
        }

        public int TickCount
        {
            get { return Snake != null ? Snake.Sim.TickCount : Tower != null ? Tower.Sim.TickCount : Rush.Sim.TickCount; }
        }

        public int MaxTicks
        {
            get { return Snake != null ? SnakeSim.MaxTicks : Tower != null ? TowerDropSim.MaxTicks : UraniumRushSim.MaxTicks; }
        }

        public bool Ended
        {
            get
            {
                return Snake != null ? Snake.Sim.Ended : Tower != null ? Tower.Sim.Ended || Tower.Sim.TickCount >= TowerDropSim.MaxTicks : Rush.Sim.Ended;
            }
        }

        /// <summary>The score as this client sees it; the server's own replay decides the real one.</summary>
        public int Score
        {
            get { return Snake != null ? Snake.Sim.Score : Tower != null ? Tower.Sim.Score : Rush.Sim.Score; }
        }

        /// <summary>Tick up to where real time says (elapsed ms x 60 / 1000), at most <see cref="MaxTicksPerStep"/> at once.</summary>
        public int Advance(long elapsedMs)
        {
            var target = (int)Math.Min(MaxTicks, Math.Max(0, elapsedMs) * 60 / 1000);
            var done = 0;
            while (!Ended && TickCount < target && done < MaxTicksPerStep)
            {
                if (Snake != null) Snake.Tick();
                else if (Tower != null) Tower.Tick();
                else Rush.Tick();
                done++;
            }

            return done;
        }

        /// <summary>Snake: U, D, L or R. False when refused (a reversal, or the same heading).</summary>
        public bool Turn(char dir)
        {
            return Snake != null && !Snake.Sim.Ended && Snake.Input(dir);
        }

        public bool Drop()
        {
            return Tower != null && !Ended && Tower.Drop();
        }

        /// <summary>Uranium Rush: chase a point on the field (0..512 px) at up to 24 px per tick.</summary>
        public bool Chase(double fieldX)
        {
            if (Rush == null || Rush.Sim.Ended)
            {
                return false;
            }

            return Rush.SetVelocity(ChaseSpeed(Rush.Sim.Collector16, fieldX));
        }

        /// <summary>The collector's speed toward a point: a third of the gap each tick, capped at 24.</summary>
        public static int ChaseSpeed(int collector16, double fieldX)
        {
            var gap = fieldX - collector16 / 16.0;
            var speed = (int)Math.Round(gap / 3.0);
            return Math.Max(-UraniumRushSim.MaxSpeed, Math.Min(UraniumRushSim.MaxSpeed, speed));
        }

        /// <summary>The encoded input log (the recorder's own encoding).</summary>
        public string Finish()
        {
            return Snake != null ? Snake.Finish() : Tower != null ? Tower.Finish() : Rush.Finish();
        }

        /// <summary>The log in games.log parts of at most <paramref name="size"/> characters.</summary>
        public static List<string> Chunks(string log, int size)
        {
            var parts = new List<string>();
            log = log ?? string.Empty;
            for (var at = 0; at < log.Length; at += size)
            {
                parts.Add(log.Substring(at, Math.Min(size, log.Length - at)));
            }

            if (parts.Count == 0)
            {
                parts.Add(string.Empty);
            }

            return parts;
        }

        /// <summary>The finish answer's flags in plain words.</summary>
        public static string FlagWords(string flags)
        {
            if (string.IsNullOrEmpty(flags))
            {
                return string.Empty;
            }

            var words = new List<string>();
            foreach (var flag in flags.Split(','))
            {
                switch (flag.Trim())
                {
                    case "every-tick": words.Add("input on nearly every tick"); break;
                    case "fast-reactions": words.Add("reactions faster than people react"); break;
                    case "perfect-play": words.Add("a result no person plays"); break;
                    case "": break;
                    default: words.Add(flag.Trim()); break;
                }
            }

            return words.Count == 0 ? string.Empty : "Flagged for the owner to check: " + string.Join(", ", words.ToArray()) + ".";
        }
    }
}

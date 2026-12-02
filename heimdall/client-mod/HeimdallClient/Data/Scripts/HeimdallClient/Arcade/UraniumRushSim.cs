// L7-14: the client mod's copy of L8's heimdall/src/Heimdall.Native.Arcade/UraniumRushSim.cs (copied at e477f6f), so the
// panel plays with the very rules the node replays. Only the namespace differs. L8's file is the reference:
// verification\Test-ArcadeMirror.ps1 fails if the two drift (golden vectors). Do not edit here; re-copy.
using System;
using System.Collections.Generic;
using System.Text;

// L8 Uranium Rush (heimdall/docs/ARCADE-DESIGN.md §4.3, §8.1 #16): the ONE simulation shared
// by the client mod and the node plugin. The owner's rules from CATCH: a 60 s shift, a
// collector moved by the mouse, uranium +1, stone -2 (never below 0), battery +2 and a
// collector 1.8x wide for 400 ticks, the owner's spawn curve (2.5 % a tick rising to 6.5 %),
// item mix (35 % stone, 5 % battery) and fall speed (3.5 rising to 6.5 px a tick). The
// owner's float maths becomes integers in 1/16 px on a fixed 512 x 512 field, so the client
// and the node agree bit for bit. Same constraints as SnakeSim.cs.

namespace HeimdallClient.Arcade
{
    public enum RushItemKind
    {
        Uranium = 0,
        Stone = 1,
        Battery = 2
    }

    /// <summary>A falling item; positions in 1/16 px (the field is 512 x 512 px).</summary>
    public sealed class RushItem
    {
        /// <summary>Spawn order from 0; the client may derive a spin from it.</summary>
        public int Id;
        public RushItemKind Kind;
        public int X16;
        public int Y16;
        public int Speed16;
    }

    /// <summary>
    /// Uranium Rush, rules version <c>uranium-rush/1</c>.
    /// <para>60 ticks per second; the shift is 3,600 ticks and always ends at tick 3,600. The
    /// only input is the collector's speed in px per tick, -24 to 24, held until it changes
    /// (the client sends <c>round(mouse x 1.5)</c>, capped).</para>
    /// <para>A tick, in the owner's order: the counter goes up (at 3,600 the shift ends);
    /// the collector moves and is kept on the field by its current width; the power-up
    /// timer counts down and sets the width (90, or 162 while it runs); maybe one item spawns
    /// (chance <c>25,000 + tick x 40,000 / 3,600</c> in a million; then the kind, then x in
    /// [30, 482), then it falls <c>56 + tick x 48 / 3,600</c> sixteenths a tick from y = -30);
    /// every item falls, newest first, and is caught when <c>457 &lt; y &lt; 487</c> and
    /// <c>2 |x - collector| &lt; width + 30</c>; items below y = 532 are gone.</para>
    /// </summary>
    public sealed class UraniumRushSim
    {
        public const string RulesVersion = "uranium-rush/1";
        public const int TicksPerSecond = 60;
        public const int ShiftTicks = 3600;
        public const int MaxTicks = ShiftTicks;
        public const int FieldWidth = 512;
        public const int FieldHeight = 512;
        public const int Scale = 16;
        public const int MaxSpeed = 24;
        public const int BaseWidth = 90;
        public const int WideWidth = 162;
        public const int PowerTicks = 400;

        private readonly SnakeRng rng;
        private readonly List<RushItem> items = new List<RushItem>();
        private int tick;
        private int velocity;
        private int collector16 = FieldWidth / 2 * Scale;
        private int width = BaseWidth;
        private int powerTimer;
        private int score;
        private int nextId;
        private bool ended;
        private int endTick = -1;
        private int uraniumSpawned;
        private int batteriesSpawned;
        private int uraniumCaught;
        private int uraniumMissed;
        private int stonesCaught;
        private int batteriesCaught;

        /// <exception cref="ArgumentException">The seed is not 64 hex characters.</exception>
        public UraniumRushSim(string seedHex)
        {
            ulong state;
            if (!SnakeRng.TryParseSeed(seedHex, out state)) throw new ArgumentException("seed must be 64 hex characters", "seedHex");
            rng = new SnakeRng(state);
        }

        public int TickCount { get { return tick; } }
        public int Score { get { return score; } }
        public bool Ended { get { return ended; } }
        public int EndTick { get { return endTick; } }
        public int Velocity { get { return velocity; } }
        /// <summary>The collector's centre in 1/16 px.</summary>
        public int Collector16 { get { return collector16; } }
        public int CollectorWidth { get { return width; } }
        public int PowerTicksLeft { get { return powerTimer; } }
        public int UraniumSpawned { get { return uraniumSpawned; } }
        public int BatteriesSpawned { get { return batteriesSpawned; } }

        /// <summary>
        /// The most a shift on this seed can score: every uranium and battery spawned (spawns
        /// never depend on input). The Controller derives the same bound from the seed
        /// (L9-12 A3).
        /// </summary>
        public static int MaxScore(string seedHex)
        {
            UraniumRushSim sim = new UraniumRushSim(seedHex);
            while (!sim.Ended) sim.Tick();
            return sim.uraniumSpawned + 2 * sim.batteriesSpawned;
        }
        public int UraniumCaught { get { return uraniumCaught; } }
        public int UraniumMissed { get { return uraniumMissed; } }
        public int StonesCaught { get { return stonesCaught; } }
        public int BatteriesCaught { get { return batteriesCaught; } }
        public int ItemCount { get { return items.Count; } }
        public RushItem ItemAt(int i) { return items[i]; }

        /// <summary>Set the collector's speed (px per tick) from now on. False (ignored) once ended or out of range.</summary>
        public bool SetVelocity(int pxPerTick)
        {
            if (ended || pxPerTick < -MaxSpeed || pxPerTick > MaxSpeed) return false;
            velocity = pxPerTick;
            return true;
        }

        public void Tick()
        {
            if (ended) return;
            tick++;
            if (tick >= ShiftTicks)
            {
                ended = true;
                endTick = tick;
                return;
            }

            collector16 += velocity * Scale;
            int half16 = width * Scale / 2;
            if (collector16 < half16) collector16 = half16;
            if (collector16 > FieldWidth * Scale - half16) collector16 = FieldWidth * Scale - half16;

            if (powerTimer > 0)
            {
                powerTimer--;
                width = WideWidth;
            }
            else
            {
                width = BaseWidth;
            }

            int chance = 25000 + tick * 40000 / ShiftTicks;
            if (rng.NextBelow(1000000) < chance)
            {
                int roll = rng.NextBelow(100);
                RushItemKind kind = roll < 35 ? RushItemKind.Stone : (roll > 94 ? RushItemKind.Battery : RushItemKind.Uranium);
                RushItem item = new RushItem();
                item.Id = nextId++;
                item.Kind = kind;
                item.X16 = (30 + rng.NextBelow(FieldWidth - 60)) * Scale;
                item.Y16 = -30 * Scale;
                item.Speed16 = 56 + tick * 48 / ShiftTicks;
                items.Add(item);
                if (kind == RushItemKind.Uranium) uraniumSpawned++;
                if (kind == RushItemKind.Battery) batteriesSpawned++;
            }

            for (int i = items.Count - 1; i >= 0; i--)
            {
                RushItem item = items[i];
                item.Y16 += item.Speed16;
                if (item.Y16 > (FieldHeight - 55) * Scale && item.Y16 < (FieldHeight - 25) * Scale)
                {
                    int dx = item.X16 - collector16;
                    if (dx < 0) dx = -dx;
                    if (2 * dx < (width + 30) * Scale)
                    {
                        Catch(item.Kind);
                        items.RemoveAt(i);
                        continue;
                    }
                }
                if (item.Y16 > (FieldHeight + 20) * Scale)
                {
                    if (item.Kind == RushItemKind.Uranium) uraniumMissed++;
                    items.RemoveAt(i);
                }
            }
        }

        private void Catch(RushItemKind kind)
        {
            if (kind == RushItemKind.Uranium)
            {
                score++;
                uraniumCaught++;
            }
            else if (kind == RushItemKind.Stone)
            {
                score = Math.Max(0, score - 2);
                stonesCaught++;
            }
            else
            {
                powerTimer = PowerTicks;
                score += 2;
                batteriesCaught++;
            }
        }
    }

    /// <summary>
    /// A Uranium Rush input log: <c>"&lt;endTick&gt;;&lt;tick&gt;=&lt;speed&gt;,..."</c>, e.g.
    /// <c>"3600;12=5,40=-24,90=0"</c>. One entry per tick at most (ticks strictly increasing,
    /// each below the end tick), speed an integer from -24 to 24 with an optional minus sign.
    /// At most 3,200 entries and 32 KB.
    /// </summary>
    public sealed class UraniumRushLog
    {
        public const int MaxEntries = 3200;
        public const int MaxTextLength = 32 * 1024;
        private readonly List<int> ticks = new List<int>();
        private readonly List<int> speeds = new List<int>();

        public int EndTick { get; set; }
        public int Count { get { return ticks.Count; } }
        public int TickAt(int i) { return ticks[i]; }
        public int SpeedAt(int i) { return speeds[i]; }

        /// <summary>Append a speed set at <paramref name="tick"/>; a second one in the same tick replaces the first.</summary>
        public void Set(int tick, int speed)
        {
            if (tick < 0) throw new ArgumentException("tick must not be negative", "tick");
            if (speed < -UraniumRushSim.MaxSpeed || speed > UraniumRushSim.MaxSpeed) throw new ArgumentException("speed out of range", "speed");
            int last = ticks.Count - 1;
            if (last >= 0 && tick < ticks[last]) throw new ArgumentException("ticks must not decrease", "tick");
            if (last >= 0 && tick == ticks[last])
            {
                speeds[last] = speed;
                return;
            }
            if (ticks.Count >= MaxEntries) throw new InvalidOperationException("input log is full");
            ticks.Add(tick);
            speeds.Add(speed);
        }

        public string Encode()
        {
            StringBuilder text = new StringBuilder(16 + ticks.Count * 8);
            LogText.AppendNumber(text, EndTick);
            text.Append(';');
            for (int i = 0; i < ticks.Count; i++)
            {
                if (i > 0) text.Append(',');
                LogText.AppendNumber(text, ticks[i]);
                text.Append('=');
                if (speeds[i] < 0) text.Append('-');
                LogText.AppendNumber(text, Math.Abs(speeds[i]));
            }
            return text.ToString();
        }

        public static bool TryDecode(string text, out UraniumRushLog log)
        {
            log = null;
            if (text == null || text.Length == 0 || text.Length > MaxTextLength) return false;
            int pos = 0;
            int end;
            if (!LogText.ReadNumber(text, ref pos, out end)) return false;
            if (pos >= text.Length || text[pos] != ';') return false;
            pos++;
            UraniumRushLog result = new UraniumRushLog();
            result.EndTick = end;
            while (pos < text.Length)
            {
                int tick;
                if (!LogText.ReadNumber(text, ref pos, out tick)) return false;
                if (pos >= text.Length || text[pos] != '=') return false;
                pos++;
                bool negative = pos < text.Length && text[pos] == '-';
                if (negative) pos++;
                int speed;
                if (!LogText.ReadNumber(text, ref pos, out speed)) return false;
                if (negative && speed == 0) return false;
                if (speed > UraniumRushSim.MaxSpeed) return false;
                if (negative) speed = -speed;
                if (result.ticks.Count > 0 && tick <= result.ticks[result.ticks.Count - 1]) return false;
                if (tick >= end) return false;
                if (result.ticks.Count >= MaxEntries) return false;
                result.ticks.Add(tick);
                result.speeds.Add(speed);
                if (pos == text.Length) break;
                if (text[pos] != ',') return false;
                pos++;
                if (pos == text.Length) return false;
            }
            log = result;
            return true;
        }
    }

    /// <summary>The client's recorder: logs only speed changes the sim accepts, at the current tick.</summary>
    public sealed class UraniumRushRecorder
    {
        private readonly UraniumRushSim sim;
        private readonly UraniumRushLog log = new UraniumRushLog();

        public UraniumRushRecorder(string seedHex)
        {
            sim = new UraniumRushSim(seedHex);
        }

        public UraniumRushSim Sim { get { return sim; } }
        public UraniumRushLog Log { get { return log; } }

        /// <summary>Set the collector's speed; logged only when it changes (and the log has room).</summary>
        public bool SetVelocity(int pxPerTick)
        {
            if (pxPerTick == sim.Velocity) return false;
            bool sameTick = log.Count > 0 && log.TickAt(log.Count - 1) == sim.TickCount;
            if (!sameTick && log.Count >= UraniumRushLog.MaxEntries) return false;
            if (!sim.SetVelocity(pxPerTick)) return false;
            log.Set(sim.TickCount, pxPerTick);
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
    /// Node-side check of a Uranium Rush run. Refusals: <c>bad-seed</c>, <c>rules-version</c>,
    /// <c>bad-log</c>, <c>too-long</c>, <c>too-fast</c>, <c>illegal-input</c>, <c>not-ended</c>
    /// (the shift always ends at tick 3,600).
    /// <para>Flag <c>perfect-play</c>: the run caught at least 90 % of the uranium that an
    /// instant bot catches on the same seed (<see cref="ReferenceCatch"/>, at least 30). The bot
    /// sees the board as a player does but reacts in the same tick, at full speed, always under
    /// the lowest uranium or battery. Offline (150 shifts each): a player aiming perfectly but
    /// reacting in 250 ms reaches 90 % of it in none, at 200 ms in 3 %, at 167 ms in 13 %;
    /// a bot reacting in 100 ms in two thirds. A flagged run still counts once the owner clears it.</para>
    /// </summary>
    public static class UraniumRushVerifier
    {
        public const int PerfectMinReference = 30;
        public const int PerfectPercent = 90;

        /// <summary>The uranium the instant bot catches on this seed (the reference for <c>perfect-play</c>).</summary>
        public static int ReferenceCatch(string seedHex)
        {
            UraniumRushSim sim = new UraniumRushSim(seedHex);
            while (!sim.Ended)
            {
                sim.SetVelocity(ChaseSpeed(sim));
                sim.Tick();
            }
            return sim.UraniumCaught;
        }

        /// <summary>The instant bot's speed this tick: toward the lowest uranium or battery still above the catch zone's floor.</summary>
        public static int ChaseSpeed(UraniumRushSim sim)
        {
            RushItem target = null;
            for (int i = 0; i < sim.ItemCount; i++)
            {
                RushItem item = sim.ItemAt(i);
                if (item.Kind == RushItemKind.Stone || item.Y16 >= (UraniumRushSim.FieldHeight - 25) * UraniumRushSim.Scale) continue;
                if (target == null || item.Y16 > target.Y16) target = item;
            }
            if (target == null) return 0;
            int delta = (target.X16 - sim.Collector16) / UraniumRushSim.Scale;
            return Math.Max(-UraniumRushSim.MaxSpeed, Math.Min(UraniumRushSim.MaxSpeed, delta));
        }
        public static ReplayVerdict Verify(string seedHex, string rulesVersion, string encodedLog, long issuedAtUnixMs, long nowUnixMs)
        {
            if (rulesVersion != UraniumRushSim.RulesVersion) return ReplayVerdict.Refuse("rules-version");
            ulong state;
            if (!SnakeRng.TryParseSeed(seedHex, out state)) return ReplayVerdict.Refuse("bad-seed");
            UraniumRushLog log;
            if (!UraniumRushLog.TryDecode(encodedLog, out log)) return ReplayVerdict.Refuse("bad-log");
            int end = log.EndTick;
            if (end > UraniumRushSim.MaxTicks) return ReplayVerdict.Refuse("too-long");
            if (LogText.TooFast(end, issuedAtUnixMs, nowUnixMs)) return ReplayVerdict.Refuse("too-fast");

            UraniumRushSim sim = new UraniumRushSim(seedHex);
            int next = 0;
            for (int t = 0; t < end; t++)
            {
                if (sim.Ended) return ReplayVerdict.Refuse("not-ended");
                if (next < log.Count && log.TickAt(next) == t)
                {
                    if (!sim.SetVelocity(log.SpeedAt(next))) return ReplayVerdict.Refuse("illegal-input");
                    next++;
                }
                sim.Tick();
            }
            if (!sim.Ended || sim.EndTick != end) return ReplayVerdict.Refuse("not-ended");

            List<string> flags = new List<string>();
            int reference = ReferenceCatch(seedHex);
            if (reference >= PerfectMinReference && sim.UraniumCaught * 100 >= reference * PerfectPercent)
            {
                flags.Add(ReplayFlags.PerfectPlay);
            }

            ReplayVerdict ok = new ReplayVerdict();
            ok.Ok = true;
            ok.Reason = "ok";
            ok.Score = sim.Score;
            ok.Ticks = sim.EndTick;
            ok.Won = true;
            ok.Flags = ReplayFlags.ToArray(flags);
            return ok;
        }
    }
}

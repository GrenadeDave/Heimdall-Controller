// L7-14: the client mod's copy of L8's heimdall/src/Heimdall.Native.Arcade/ArcadeReplay.cs (copied at e477f6f), so the
// panel plays with the very rules the node replays. Only the namespace differs. L8's file is the reference:
// verification\Test-ArcadeMirror.ps1 fails if the two drift (golden vectors). Do not edit here; re-copy.
using System;
using System.Collections.Generic;
using System.Text;

// L8 A3 (heimdall/docs/ARCADE-DESIGN.md §4.3): what every replayed arcade game shares, for
// both the client mod and the node plugin. Same rules as SnakeSim.cs: the C# 5 subset,
// inside the ModAPI whitelist, integers only, no IO, no threads, no System.Random.

namespace HeimdallClient.Arcade
{
    /// <summary>The node's verdict on a replayed run (Tower Drop, Uranium Rush).</summary>
    public sealed class ReplayVerdict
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
        /// Bot and perfect-play flags (design §4.3), empty for an ordinary run. A flagged run
        /// is verified and kept, but does not count on a board until the owner clears it.
        /// </summary>
        public string[] Flags = new string[0];

        internal static ReplayVerdict Refuse(string reason)
        {
            ReplayVerdict v = new ReplayVerdict();
            v.Ok = false;
            v.Reason = reason;
            return v;
        }
    }

    /// <summary>
    /// The timing checks behind the flags (design §4.3: "no input lands on every tick for
    /// 5 minutes, and humanly impossible reaction times are flagged").
    /// <list type="bullet">
    /// <item><c>every-tick</c>: inside some 5-minute window (18,000 ticks) inputs land on at
    /// least 95 % of the ticks.</item>
    /// <item><c>fast-reactions</c>: at least 20 reactions to something new on the board, with a
    /// median under 9 ticks (150 ms). People react in about 200 to 250 ms.</item>
    /// <item><c>perfect-play</c>: a game-specific result no person plays (see each game).</item>
    /// </list>
    /// </summary>
    public static class ReplayFlags
    {
        public const string EveryTick = "every-tick";
        public const string FastReactions = "fast-reactions";
        public const string PerfectPlay = "perfect-play";
        public const int EveryTickWindow = 18000;
        public const int EveryTickPercent = 95;
        public const int MinReactions = 20;
        public const int MedianReactionTicks = 9;

        /// <summary>True when some 18,000-tick window has inputs on at least 95 % of its ticks.</summary>
        public static bool InputsOnEveryTick(IList<int> inputTicks)
        {
            List<int> distinct = new List<int>();
            for (int i = 0; i < inputTicks.Count; i++)
            {
                if (distinct.Count == 0 || distinct[distinct.Count - 1] != inputTicks[i]) distinct.Add(inputTicks[i]);
            }
            long needed = (long)EveryTickWindow * EveryTickPercent / 100;
            int first = 0;
            for (int last = 0; last < distinct.Count; last++)
            {
                while (distinct[last] - distinct[first] >= EveryTickWindow) first++;
                if (last - first + 1 >= needed) return true;
            }
            return false;
        }

        /// <summary>True for at least 20 reaction samples (in ticks) with a median under 9 ticks.</summary>
        public static bool ReactsTooFast(List<int> reactions)
        {
            if (reactions.Count < MinReactions) return false;
            List<int> sorted = new List<int>(reactions);
            sorted.Sort();
            return sorted[(sorted.Count - 1) / 2] < MedianReactionTicks;
        }

        internal static string[] ToArray(List<string> flags)
        {
            return flags.ToArray();
        }
    }

    /// <summary>Strict number reading and writing for the input logs (no sign, no leading zeros).</summary>
    internal static class LogText
    {
        private const int MaxDigits = 9;

        public static bool ReadNumber(string text, ref int pos, out int value)
        {
            value = 0;
            int begin = pos;
            while (pos < text.Length && text[pos] >= '0' && text[pos] <= '9')
            {
                if (pos - begin >= MaxDigits) return false;
                value = value * 10 + (text[pos] - '0');
                pos++;
            }
            int digits = pos - begin;
            if (digits == 0) return false;
            if (digits > 1 && text[begin] == '0') return false;
            return true;
        }

        public static void AppendNumber(StringBuilder text, int value)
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

        /// <summary>The run must not be longer than the time since the node issued it allows.</summary>
        public static bool TooFast(int endTick, long issuedAtUnixMs, long nowUnixMs)
        {
            return (long)endTick > SnakeVerifier.AllowedTicks(issuedAtUnixMs, nowUnixMs);
        }
    }
}

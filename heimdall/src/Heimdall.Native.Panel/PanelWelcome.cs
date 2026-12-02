using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;
using HeimdallClient;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// 0.2.0 (POST-RELEASE 0b): the Welcome page and the first-join tour, from
    /// L5-18's Commands slots (L5 decides; the panel shows):
    ///
    /// <c>heimdall.welcome.v1.state</c> = <c>Func&lt;string steamId, IDictionary&lt;string, object&gt;&gt;</c>
    /// (game thread, never blocks): {schema heimdall.welcome.v1, state
    /// ready|loading|unavailable, mode first|every|off, showWelcome, firstJoin,
    /// offerTutorial, tutorial new|done|never, motd (the owner's "Rules and
    /// welcome text"), firstSeenUnixMs, atUnixMs}.
    ///
    /// <c>heimdall.welcome.v1.tutorial</c> = <c>Func&lt;string steamId, string state, bool&gt;</c>:
    /// "done" (tour finished) or "never" (Don't show again); true when queued.
    /// Skip and a replay from the Tutorial button call nothing.
    ///
    /// Absent slot, null, a throw, or a shape it does not know: "unavailable",
    /// and nothing opens on join (the Tutorial button still works on the client).
    ///
    /// Engine-free: compiled into the verification tests (C# 5).
    /// </summary>
    public sealed class WelcomeSnapshot
    {
        public string State = "unavailable";
        public string Motd = string.Empty;
        public string OpenOn = WelcomeView.DefaultOpenOn;
        public bool ShowWelcome;
        public bool FirstJoin;
        public bool OfferTutorial;
        /// <summary>offer (L5's offerTutorial), else L5's tutorial flag: new, done or never.</summary>
        public string Tour = "done";
    }

    public static class WelcomeView
    {
        public const string Slot = "heimdall.welcome.v1.state";
        public const string TutorialSlot = "heimdall.welcome.v1.tutorial";
        public const string Schema = "heimdall.welcome.v1";
        public const string DefaultOpenOn = "first";
        public const int CooldownSeconds = 2;
        public const int TourCooldownSeconds = 2;
        public const int MaxMotdChars = 2000;
        public const int MaxLineChars = 300;
        public const int MaxLines = 60;
        public const int Columns = 2;
        public const string Ellipsis = "...";

        /// <summary>The slot's answer to "read", made safe. Unknown values fall back to the defaults.</summary>
        public static WelcomeSnapshot Read(IDictionary<string, object> data)
        {
            var snapshot = new WelcomeSnapshot();
            if (data == null)
            {
                return snapshot;
            }

            var schema = Str(data, "schema");
            if (schema.Length > 0 && schema != Schema)
            {
                return snapshot;
            }

            var state = Str(data, "state");
            if (state != "ready" && state != "loading")
            {
                return snapshot;
            }

            snapshot.State = state;
            snapshot.Motd = Str(data, "motd");
            var mode = Str(data, "mode");
            snapshot.OpenOn = mode == "first" || mode == "every" || mode == "off" ? mode : DefaultOpenOn;
            snapshot.ShowWelcome = Flag(data, "showWelcome");
            snapshot.FirstJoin = Flag(data, "firstJoin");
            snapshot.OfferTutorial = Flag(data, "offerTutorial");
            var tutorial = Str(data, "tutorial");
            snapshot.Tour = snapshot.OfferTutorial ? "offer" : tutorial == "new" || tutorial == "done" || tutorial == "never" ? tutorial : "done";
            return snapshot;
        }

        /// <summary>
        /// On join only: open the panel on the Welcome page when L5 says so (showWelcome) or offers the tour.
        /// The owner's join.welcome = off means the panel never opens by itself (COMMANDS.md §23), even on a
        /// first join with the tour still to offer; the tour card still shows if the player opens Welcome.
        /// </summary>
        public static bool ShouldOpen(WelcomeSnapshot snapshot, bool join)
        {
            if (!join || snapshot.State != "ready" || snapshot.OpenOn == "off")
            {
                return false;
            }

            return snapshot.ShowWelcome || snapshot.OfferTutorial;
        }

        /// <summary>"welcome.tour done|never": the state for L5's tutorial slot, or null for anything else.</summary>
        public static string TourFlag(IList<string> args)
        {
            if (args == null || args.Count != 1)
            {
                return null;
            }

            return args[0] == "done" || args[0] == "never" ? args[0] : null;
        }

        /// <summary>"welcome.show" or "welcome.show join"; anything else is refused.</summary>
        public static bool TryJoin(IList<string> args, out bool join)
        {
            join = false;
            if (args == null || args.Count == 0)
            {
                return true;
            }

            if (args.Count == 1 && args[0] == "join")
            {
                join = true;
                return true;
            }

            return false;
        }

        /// <summary>The owner's text as lines: no control characters, each line and the whole text capped.</summary>
        public static List<string> Lines(string text, int maxChars)
        {
            var lines = new List<string>();
            if (string.IsNullOrEmpty(text))
            {
                return lines;
            }

            var cut = false;
            if (text.Length > maxChars)
            {
                text = Cut(text, maxChars);
                cut = true;
            }

            var raw = text.Replace("\r\n", "\n").Replace('\r', '\n').Split('\n');
            foreach (var part in raw)
            {
                if (lines.Count >= MaxLines)
                {
                    cut = true;
                    break;
                }

                var line = Clean(part).TrimEnd();
                if (line.Length > MaxLineChars)
                {
                    line = Cut(line, MaxLineChars - Ellipsis.Length) + Ellipsis;
                }

                lines.Add(line);
            }

            // No blank lines at either end.
            while (lines.Count > 0 && lines[lines.Count - 1].Length == 0)
            {
                lines.RemoveAt(lines.Count - 1);
            }

            while (lines.Count > 0 && lines[0].Length == 0)
            {
                lines.RemoveAt(0);
            }

            if (cut && lines.Count > 0 && !lines[lines.Count - 1].EndsWith(Ellipsis, StringComparison.Ordinal))
            {
                var last = lines[lines.Count - 1];
                lines[lines.Count - 1] = Cut(last, MaxLineChars - Ellipsis.Length) + Ellipsis;
            }

            return lines;
        }

        public static string Meta(WelcomeSnapshot snapshot, bool open)
        {
            return "state=" + snapshot.State + ";open=" + (open ? "1" : "0") + ";tour=" + snapshot.Tour + ";openOn=" + snapshot.OpenOn
                + ";firstJoin=" + (snapshot.FirstJoin ? "1" : "0")
                + ";motdLines=" + Lines(snapshot.Motd, MaxMotdChars).Count.ToString(CultureInfo.InvariantCulture);
        }

        /// <summary>Rows of (kind, line): "motd" lines (the owner's welcome and rules text).</summary>
        public static string[] Cells(WelcomeSnapshot snapshot)
        {
            var cells = new List<string>();
            foreach (var line in Lines(snapshot.Motd, MaxMotdChars))
            {
                cells.Add("motd");
                cells.Add(line);
            }

            return cells.ToArray();
        }

        /// <summary>The status line of the answer (the page itself shows the text).</summary>
        public static string Text(WelcomeSnapshot snapshot)
        {
            switch (snapshot.State)
            {
                case "loading": return "Loading the welcome message...";
                case "unavailable": return "The welcome message is unavailable on this server.";
                default:
                    return Lines(snapshot.Motd, MaxMotdChars).Count == 0 ? "The owner has not written a welcome message or rules yet." : string.Empty;
            }
        }

        /// <summary>!panel welcome in chat: the same words.</summary>
        public static string ChatText(WelcomeSnapshot snapshot)
        {
            if (snapshot.State != "ready")
            {
                return Text(snapshot);
            }

            var motd = Lines(snapshot.Motd, MaxMotdChars);
            return motd.Count > 0 ? string.Join("\n", motd.ToArray()) : Text(snapshot);
        }

        /// <summary>The first <paramref name="max"/> chars, never ending on half an emoji (the wire's UTF-8 refuses a lone surrogate).</summary>
        public static string Cut(string text, int max)
        {
            if (text.Length <= max)
            {
                return text;
            }

            var end = max > 0 && char.IsHighSurrogate(text[max - 1]) ? max - 1 : max;
            return text.Substring(0, end);
        }

        private static bool Flag(IDictionary<string, object> data, string key)
        {
            object value;
            return data.TryGetValue(key, out value) && value is bool && (bool)value;
        }

        private static string Str(IDictionary<string, object> data, string key)
        {
            object value;
            return data.TryGetValue(key, out value) && value is string ? (string)value : string.Empty;
        }

        /// <summary>Tabs become spaces; other control, bidi and zero-width characters, and half emoji, go (the wire refuses them).</summary>
        private static string Clean(string line)
        {
            var text = new StringBuilder(line.Length);
            for (var i = 0; i < line.Length; i++)
            {
                var c = line[i];
                if (char.IsHighSurrogate(c) && i + 1 < line.Length && char.IsLowSurrogate(line[i + 1]))
                {
                    text.Append(c).Append(line[i + 1]);
                    i++;
                }
                else if (char.IsSurrogate(c))
                {
                    // A lone half of a pair is not UTF-8: drop it.
                }
                else if (c == '\t')
                {
                    text.Append(' ');
                }
                else if (!(c < 0x20 || c == 0x7F || (c >= 0x80 && c <= 0x9F) || (c >= 0x200B && c <= 0x200F)
                    || (c >= 0x202A && c <= 0x202E) || (c >= 0x2066 && c <= 0x2069) || c == 0xFEFF || c == 0x061C))
                {
                    // The same characters the wire refuses (HeimdallPanelMessage.HasControl): bidi and zero-width ones too.
                    text.Append(c);
                }
            }

            return text.ToString();
        }
    }
}

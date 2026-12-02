using System;

namespace HeimdallClient
{
    /// <summary>
    /// Text widths for the panel, without the game: the "White" font's advance
    /// widths (Content\Fonts\white\FontDataPA.xml, build 26815074) and the
    /// engine's measuring rule, read from MyFont.MeasureString and
    /// MyGuiManager.MeasureString: pixels = (sum of advance widths + spacing
    /// between characters) x scale x 0.7783784 x (screen height / 1080), and a
    /// normalized screen-space width divides by the 4:3 safe GUI box (height x
    /// 4/3). So a width in the panel's normalized units does not depend on the
    /// resolution: 1920x1080 and 1280x720 lay out the same. L7-07.
    /// </summary>
    public static class HeimdallPanelText
    {
        /// <summary>Normalized units per font pixel at scale 1 (0.7783784 / 1440).</summary>
        public const float UnitsPerPixel = 0.7783784f / 1440f;

        /// <summary>Line height at scale 1, normalized (37 px x 0.7783784 / 1080).</summary>
        public const float LineHeight = 37f * 0.7783784f / 1080f;

        /// <summary>The font's spacing between characters is not in its XML; one pixel is assumed (a little wide is safe).</summary>
        public const int Spacing = 1;

        /// <summary>Characters the font does not list measure as a wide one.</summary>
        public const int UnknownWidth = 21;

        private static readonly byte[] Ascii =
        {
            8, 8, 10, 19, 20, 24, 20, 6, 9, 9, 11, 18, 9, 10, 9, 14, 19, 9, 19, 17, 19, 19, 19, 16,
            19, 19, 9, 9, 18, 18, 18, 16, 25, 21, 21, 19, 21, 18, 17, 20, 20, 8, 16, 17, 15, 26, 21, 21,
            20, 21, 21, 21, 17, 20, 20, 31, 19, 20, 19, 9, 12, 9, 18, 15, 8, 17, 17, 16, 17, 17, 9, 17,
            17, 8, 8, 17, 8, 27, 17, 17, 17, 17, 10, 17, 9, 17, 15, 27, 15, 17, 16, 9, 6, 9, 18
        };

        /// <summary>U+00A0 to U+017F (0: not in the font).</summary>
        private static readonly byte[] Latin =
        {
            8, 8, 16, 17, 19, 19, 6, 20, 8, 25, 10, 15, 18, 10, 25, 8, 12, 18, 11, 11, 8, 17, 18, 9,
            8, 11, 10, 15, 27, 29, 28, 16, 21, 21, 21, 21, 21, 21, 31, 19, 18, 18, 18, 18, 8, 8, 8, 8,
            21, 21, 21, 21, 21, 21, 21, 18, 21, 20, 20, 20, 20, 17, 20, 19, 17, 17, 17, 17, 17, 17, 28, 16,
            17, 17, 17, 17, 8, 8, 8, 8, 17, 17, 17, 17, 17, 17, 17, 18, 17, 17, 17, 17, 17, 17, 17, 17,
            20, 17, 21, 17, 21, 17, 19, 16, 19, 16, 19, 16, 19, 16, 21, 17, 21, 17, 18, 17, 18, 17, 18, 17,
            18, 17, 18, 17, 20, 17, 20, 17, 20, 17, 20, 17, 20, 17, 20, 17, 8, 8, 8, 8, 0, 0, 8, 8,
            8, 8, 24, 14, 16, 8, 17, 17, 0, 15, 8, 15, 8, 15, 8, 15, 10, 15, 8, 21, 17, 21, 17, 21,
            17, 17, 0, 0, 21, 17, 21, 17, 21, 17, 31, 28, 21, 10, 21, 10, 21, 10, 21, 17, 21, 17, 21, 17,
            21, 17, 17, 9, 17, 9, 17, 9, 20, 17, 20, 17, 20, 17, 20, 17, 20, 17, 20, 17, 31, 27, 17, 17,
            17, 19, 16, 19, 16, 19, 16, 0
        };

        public static int Advance(char c)
        {
            if (c >= 32 && c < 127)
            {
                return Ascii[c - 32];
            }

            if (c >= 0xA0 && c < 0x180 && Latin[c - 0xA0] > 0)
            {
                return Latin[c - 0xA0];
            }

            return UnknownWidth;
        }

        /// <summary>The width of one line of text at this scale, in normalized units.</summary>
        public static float Width(string text, float scale)
        {
            if (string.IsNullOrEmpty(text))
            {
                return 0f;
            }

            var pixels = 0;
            foreach (var c in text)
            {
                pixels += Advance(c);
            }

            pixels += Spacing * (text.Length - 1);
            return pixels * scale * UnitsPerPixel;
        }

        /// <summary>The text, cut with "..." so it fits <paramref name="maxWidth"/> (normalized) at this scale.</summary>
        public static string Fit(string text, float scale, float maxWidth)
        {
            text = text ?? string.Empty;
            if (maxWidth <= 0f || Width(text, scale) <= maxWidth)
            {
                return text;
            }

            const string dots = "...";
            var budget = maxWidth - Width(dots, scale);
            var length = text.Length;
            while (length > 0 && Width(text.Substring(0, length), scale) > budget)
            {
                length--;
            }

            return length == 0 ? dots : text.Substring(0, length).TrimEnd() + dots;
        }

        /// <summary>Word-wrapped lines that each fit <paramref name="maxWidth"/>, at most <paramref name="maxLines"/> (the last one cut).</summary>
        public static System.Collections.Generic.List<string> Wrap(string text, float scale, float maxWidth, int maxLines)
        {
            var lines = new System.Collections.Generic.List<string>();
            var cut = false;
            foreach (var paragraph in (text ?? string.Empty).Replace("\r", string.Empty).Split('\n'))
            {
                var line = string.Empty;
                foreach (var word in paragraph.Split(' '))
                {
                    var next = line.Length == 0 ? word : line + " " + word;
                    if (line.Length > 0 && Width(next, scale) > maxWidth)
                    {
                        lines.Add(line);
                        line = word;
                    }
                    else
                    {
                        line = next;
                    }
                }

                lines.Add(line);
            }

            while (lines.Count > 0 && lines[lines.Count - 1].Length == 0)
            {
                lines.RemoveAt(lines.Count - 1);
            }

            if (lines.Count > maxLines)
            {
                lines.RemoveRange(maxLines, lines.Count - maxLines);
                cut = true;
            }

            for (var i = 0; i < lines.Count; i++)
            {
                var last = cut && i == lines.Count - 1;
                lines[i] = Fit(last ? lines[i] + " ..." : lines[i], scale, maxWidth);
            }

            return lines;
        }
    }
}

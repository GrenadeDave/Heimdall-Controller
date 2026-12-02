using System;
using System.IO;
using System.Text;
using System.Xml;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5-18b (L9-13 #17): keeps the owner's Keen message of the day safe while
    /// it is blanked in memory for the Welcome page. Engine-free, C# 5.
    ///
    /// - Before the first blank, the original text and URL are written to a
    ///   sidecar file. If the sidecar can't be written, nothing is blanked.
    /// - If something saves Keen's cfg while it is blank, the plugin sees a
    ///   blank MOTD in the file (<see cref="CfgMotdBlank"/>). It then puts the
    ///   text back and saves the cfg again.
    /// - After a crash, the sidecar is still there on the next start. The
    ///   original goes back into memory (and into the cfg, if that was saved
    ///   blank) before anything is blanked again.
    /// - A clean restore deletes the sidecar.
    ///
    /// Only a blank that Heimdall caused is undone (L0, after L5-18b). While a
    /// world runs, Keen saves the cfg from memory (on a ban, and once for the
    /// dedicated ID), and memory is blank while Heimdall blanks it. So a blank
    /// cfg is Heimdall's when it is exactly what Keen would write from memory
    /// now; anything else is the owner's edit, and it stands. New text the
    /// owner writes (in the cfg or in memory) replaces the held original.
    /// After a crash, a blank cfg is Heimdall's only if it was written before
    /// the plugin's last heartbeat (plus <see cref="BeatSlackMs"/>).
    /// </summary>
    public sealed class KeenMotdGuard
    {
        public const string FileName = "keen-motd.txt";
        public const string Header = "heimdall.keen-motd.v1";
        /// <summary>A blank cfg written this long after the last heartbeat is the owner's.</summary>
        public const long BeatSlackMs = 60 * 1000;

        private readonly string _path;

        public KeenMotdGuard(string path)
        {
            _path = path;
        }

        public string SidecarPath
        {
            get { return _path; }
        }

        /// <summary>
        /// Write the original before blanking (and again at each heartbeat,
        /// <paramref name="heartbeatUnixMs"/>). False means don't blank.
        /// </summary>
        public bool Hold(string motd, string url, long heartbeatUnixMs)
        {
            try
            {
                var text = Header + "\n" + Encode(motd) + "\n" + Encode(url) + "\n" +
                           heartbeatUnixMs.ToString(System.Globalization.CultureInfo.InvariantCulture) + "\n";
                var temporary = _path + ".tmp";
                File.WriteAllText(temporary, text, new UTF8Encoding(false));
                if (File.Exists(_path))
                {
                    File.Delete(_path);
                }

                File.Move(temporary, _path);
                return true;
            }
            catch (Exception)
            {
                return false;
            }
        }

        /// <summary>
        /// The original a crash left behind, and the plugin's last heartbeat
        /// (0 when unknown). False when there is none, or it can't be read.
        /// </summary>
        public bool TryRecover(out string motd, out string url, out long heartbeatUnixMs)
        {
            motd = null;
            url = null;
            heartbeatUnixMs = 0;
            try
            {
                if (!File.Exists(_path))
                {
                    return false;
                }

                var lines = File.ReadAllText(_path, Encoding.UTF8).Split('\n');
                if (lines.Length < 3 || lines[0] != Header)
                {
                    return false;
                }

                motd = Decode(lines[1]);
                url = Decode(lines[2]);
                long beat;
                if (lines.Length > 3 && long.TryParse(lines[3].Trim(), System.Globalization.NumberStyles.None, System.Globalization.CultureInfo.InvariantCulture, out beat))
                {
                    heartbeatUnixMs = beat;
                }

                return motd != null && url != null;
            }
            catch (Exception)
            {
                return false;
            }
        }

        /// <summary>The original is back in place: forget it.</summary>
        public void Release()
        {
            try
            {
                if (File.Exists(_path))
                {
                    File.Delete(_path);
                }
            }
            catch (Exception)
            {
                // Kept; the next start puts back the same text, which is harmless.
            }
        }

        /// <summary>
        /// Does this cfg file text have a blank MessageOfTheDay and MessageOfTheDayUrl?
        /// Null when the text isn't a readable cfg, so the caller does nothing.
        /// </summary>
        public static bool? CfgMotdBlank(string xml)
        {
            string motd;
            string url;
            if (!TryReadCfgMotd(xml, out motd, out url))
            {
                return null;
            }

            return motd.Trim().Length == 0 && url.Trim().Length == 0;
        }

        /// <summary>The cfg's MessageOfTheDay and MessageOfTheDayUrl (empty when missing). False when unreadable.</summary>
        public static bool TryReadCfgMotd(string xml, out string motd, out string url)
        {
            motd = null;
            url = null;
            if (string.IsNullOrEmpty(xml))
            {
                return false;
            }

            try
            {
                var document = new XmlDocument();
                document.XmlResolver = null;
                using (var reader = XmlReader.Create(new StringReader(xml), new XmlReaderSettings { DtdProcessing = DtdProcessing.Prohibit, XmlResolver = null }))
                {
                    document.Load(reader);
                }

                if (document.DocumentElement == null)
                {
                    return false;
                }

                motd = Text(document.DocumentElement, "MessageOfTheDay");
                url = Text(document.DocumentElement, "MessageOfTheDayUrl");
                return true;
            }
            catch (Exception)
            {
                return false;
            }
        }

        /// <summary>
        /// What the cfg on disk says while Heimdall holds <paramref name="heldMotd"/>
        /// and <paramref name="heldUrl"/>. <paramref name="keenWouldWrite"/> is what
        /// Keen's own Save writes from memory now (null when it couldn't be made).
        /// </summary>
        public static KeenCfgVerdict Judge(string cfgText, string keenWouldWrite, string heldMotd, string heldUrl)
        {
            string motd;
            string url;
            if (!TryReadCfgMotd(cfgText, out motd, out url))
            {
                return KeenCfgVerdict.Unknown;
            }

            if (motd.Trim().Length > 0 || url.Trim().Length > 0)
            {
                return Lines(motd) == Lines(heldMotd) && Lines(url) == Lines(heldUrl) ? KeenCfgVerdict.Unchanged : KeenCfgVerdict.OwnerText;
            }

            if ((heldMotd ?? string.Empty).Length == 0 && (heldUrl ?? string.Empty).Length == 0)
            {
                return KeenCfgVerdict.Unchanged;
            }

            if (keenWouldWrite == null)
            {
                return KeenCfgVerdict.HeimdallBlank; // Can't tell: keep the owner's text safe.
            }

            return SameFile(cfgText, keenWouldWrite) ? KeenCfgVerdict.HeimdallBlank : KeenCfgVerdict.OwnerBlank;
        }

        /// <summary>After a crash: was a blank cfg written while the plugin still ran?</summary>
        public static bool BlankIsOurs(long cfgWrittenUnixMs, long heartbeatUnixMs)
        {
            return heartbeatUnixMs <= 0 || cfgWrittenUnixMs <= heartbeatUnixMs + BeatSlackMs;
        }

        private static string Text(XmlElement root, string name)
        {
            var node = root.SelectSingleNode(name);
            return node == null ? string.Empty : node.InnerText;
        }

        private static string Lines(string value)
        {
            return (value ?? string.Empty).Replace("\r\n", "\n").Replace('\r', '\n');
        }

        private static bool SameFile(string a, string b)
        {
            return string.Equals(Lines(a).TrimStart('\uFEFF').Trim(), Lines(b).TrimStart('\uFEFF').Trim(), StringComparison.Ordinal);
        }

        private static string Encode(string value)
        {
            return Convert.ToBase64String(Encoding.UTF8.GetBytes(value ?? string.Empty));
        }

        private static string Decode(string value)
        {
            try
            {
                return Encoding.UTF8.GetString(Convert.FromBase64String(value.Trim()));
            }
            catch (Exception)
            {
                return null;
            }
        }
    }

    /// <summary>What <see cref="KeenMotdGuard.Judge"/> found in Keen's cfg.</summary>
    public enum KeenCfgVerdict
    {
        /// <summary>Unreadable: do nothing.</summary>
        Unknown,
        /// <summary>The held text, or nothing to protect.</summary>
        Unchanged,
        /// <summary>The owner wrote new text: hold it instead.</summary>
        OwnerText,
        /// <summary>Keen saved Heimdall's blank memory: put the text back.</summary>
        HeimdallBlank,
        /// <summary>The owner emptied it: leave it blank and stop holding.</summary>
        OwnerBlank
    }
}

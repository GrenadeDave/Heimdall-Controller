// L7-07 layout harness: draws every panel page with the preview answers
// (and with empty, failed and long answers) through the real screen code,
// and checks each drawn text against the White font's real widths
// (HeimdallPanelText, from FontDataPA.xml and the engine's measuring rule).
//
// The panel lays out in the 4:3 safe GUI box with widths independent of the
// resolution, so 1920x1080 and 1280x720 give the same layout; the report also
// gives each text size in pixels at both, for legibility.
using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Reflection;
using HeimdallClient;
using Sandbox.ModAPI;
using VRage.Input;

internal static class LayoutHarness
{
    private const float Left = 0.08f, Top = 0.09f, Width = 0.84f, Height = 0.82f, SidebarWidth = 0.16f, StatusTop = Top + Height - 0.045f;
    private static readonly List<string> Problems = new List<string>();
    private static readonly List<string> Notes = new List<string>();
    private static readonly List<string> Lines = new List<string>();
    private static int _frames;
    private static readonly Dictionary<float, int> Scales = new Dictionary<float, int>();

    private static int Main(string[] args)
    {
        var outDir = args.Length > 0 ? args[0] : ".";
        Directory.CreateDirectory(outDir);

        // Every page with the preview answers (the preview is staff with Games on).
        var pages = (string[])typeof(HeimdallPanelScreen).GetField("Pages", BindingFlags.NonPublic | BindingFlags.Static).GetValue(null);
        for (var page = 0; page < pages.Length; page++)
        {
            var s = Open();
            ShowPage(s.Screen, page);
            Settle(s);
            Check(s, "page " + pages[page]);
            var sidebar = Recorder.Texts.Where(t => t.X < Left + SidebarWidth && t.Y > Top + 0.06f && Array.IndexOf(pages, t.Text) >= 0).Select(t => t.Text).ToList();
            if (sidebar.Count != pages.Length)
            {
                Problems.Add("page " + pages[page] + ": the preview (staff, Games on) shows " + sidebar.Count + " of " + pages.Length + " pages: " + string.Join(", ", sidebar));
            }
            Snapshot("page " + pages[page]);
            if (pages[page] == "Games")
            {
                // L8-A2's rows, read-only: each must read in full ("Not open here yet", "1 player").
                var drawn = Recorder.Texts.Select(t => t.Text).ToList();
                Lines.Add("games rows: " + string.Join(" | ", drawn.Where(t => t == "Blackjack" || t == "Klang Chess" || t == "Snake" || t.EndsWith("player") || t.EndsWith("players") || t == "Open" || t == "Not open here yet")));
                foreach (var want in new[] { "Blackjack", "Klang Chess", "Snake", "1 player", "1-2 players", "Open", "Not open here yet", "Prizes this week: on" })
                {
                    if (!drawn.Contains(want))
                    {
                        Problems.Add("page Games: \"" + want + "\" is not drawn in full");
                    }
                }

                if (drawn.Any(t => t == "Coming soon" || t == "Klang Roulette" || t == "1 players"))
                {
                    Problems.Add("page Games: an A2 row reads wrong (Coming soon, Roulette or \"1 players\")");
                }
            }

            Scroll(s, "page " + pages[page]);
        }

        // Sub-views: a grid profile, the admin player's grids and an inspect.
        {
            var s = Open();
            ClickFirst(s, HeimdallPanelMessage.OpProfile);
            Settle(s);
            Check(s, "view My grids > Profile");
            Snapshot("view My grids - Profile");
            var s2 = Open();
            ShowPage(s2.Screen, Index(pages, "Admin"));
            Settle(s2);
            ClickFirst(s2, HeimdallPanelMessage.OpAdminGrids);
            Settle(s2);
            Check(s2, "view Admin > player's grids");
            Snapshot("view Admin - player grids");
            ClickFirst(s2, HeimdallPanelMessage.OpAdminInspect);
            Settle(s2);
            Check(s2, "view Admin > inspect");
            Snapshot("view Admin - profile");
        }

        // Every question in the confirm bar.
        foreach (var spec in new[]
        {
            new[] { "My grids", HeimdallPanelMessage.OpFix }, new[] { "My grids", HeimdallPanelMessage.OpKeep }, new[] { "Teleport", HeimdallPanelMessage.OpSpawn },
            new[] { "Backups", HeimdallPanelMessage.OpRestore }, new[] { "Kits", HeimdallPanelMessage.OpKitClaim }, new[] { "Admin", HeimdallPanelMessage.OpAdminGoto }
        })
        {
            var s = Open();
            ShowPage(s.Screen, Index(pages, spec[0]));
            Settle(s);
            if (!ClickFirst(s, spec[1], true))
            {
                Problems.Add("confirm " + spec[1] + ": no such button on " + spec[0]);
                continue;
            }

            s.Screen.HarnessDraw();
            Check(s, "confirm " + spec[1]);
            Snapshot("confirm " + spec[1]);
            // Esc cancels the question and keeps the panel open; a second Esc closes it.
            s.Screen.HarnessEscape();
            s.Screen.HarnessDraw();
            var asking = Recorder.Texts.Any(t => t.Text == "Confirm");
            if (asking || s.Screen.Closed)
            {
                Problems.Add("confirm " + spec[1] + ": Esc should cancel the question and keep the panel open (asking=" + asking + ", closed=" + s.Screen.Closed + ")");
            }
        }

        // Esc with no question closes.
        {
            var s = Open();
            s.Screen.HarnessEscape();
            if (!s.Screen.Closed)
            {
                Problems.Add("Esc with no question should close the panel");
            }
        }

        // Keyboard: Tab and Shift+Tab walk the pages; PageDown scrolls the rules.
        {
            var s = Open();
            var before = Page(s.Screen);
            Key(s, MyKeys.Tab, false);
            var after = Page(s.Screen);
            Key(s, MyKeys.Tab, true);
            var back = Page(s.Screen);
            if (after == before || back != before)
            {
                Problems.Add("Tab / Shift+Tab should move to the next / previous page (" + before + " -> " + after + " -> " + back + ")");
            }

            ShowPage(s.Screen, Index(pages, "Server rules"));
            Settle(s);
            var rules = new List<string>();
            for (var i = 0; i < 80; i++) { rules.AddRange(new[] { "Group " + (i / 10), "Setting " + i, "Value " + i }); }
            Deliver(s, Answer(HeimdallPanelMessage.OpRules, "ok", "", "rows=80", 3, rules.ToArray()));
            s.Screen.HarnessDraw();
            Key(s, MyKeys.PageDown, false);
            if ((int)Field(s.Screen, "_scroll") == 0)
            {
                Problems.Add("PageDown should scroll a long page");
            }
        }

        // Players do not see staff pages; with Games off there is no Games entry.
        {
            var s = Open();
            // L7-13: the Controller says this rank has no staff command (the preview's caps are an admin's).
            Deliver(s, Answer(HeimdallPanelMessage.OpStaffCaps, "ok", "", "state=ready;rank=player;base=player;staff=0", 9,
                new[] { "c", "help", "Lists the commands you can use.", "!help [command]", "player", "0", "0", "0", "0" }));
            Deliver(s, Answer(HeimdallPanelMessage.OpGrids, "ok", "", "grids=0;games=0;rank=player", 0, new string[0]));
            s.Screen.HarnessDraw();
            var labels = Recorder.Texts.Select(t => t.Text).ToList();
            if (labels.Contains("Admin") || labels.Contains("Games"))
            {
                Problems.Add("a player with Games off sees: " + string.Join(", ", labels.Where(l => l == "Admin" || l == "Games")));
            }

            Lines.Add("player view sidebar: " + string.Join(" | ", Recorder.Texts.Where(t => t.X < Left + SidebarWidth && t.Y > Top + 0.06f).Select(t => t.Text)));
        }

        // Empty answers on every page: something must say what is (not) there.
        foreach (var spec in new[]
        {
            new[] { "My grids", HeimdallPanelMessage.OpGrids, "grids=0;shown=0;blocks=0;pcu=0;pcuLimit=-1;fix=1;games=1;rank=admin" },
            new[] { "Block limits", HeimdallPanelMessage.OpLimits, "mode=NONE;pcu=0;pcuMax=-1;blocks=0;blocksMax=0;maxGridSize=0" },
            new[] { "Kits", HeimdallPanelMessage.OpKits, "kitsState=ready;revision=1;nowUnixMs=0;balance=0;rank=player;tiles=0" },
            new[] { "Games", HeimdallPanelMessage.OpGames, "state=ready;balance=0;free=0;bought=0;arriving=0;held=0;dailyGift=0;giftToday=0;freeCap=0;notices=0;history=0;gameCount=0" },
            new[] { "Teleport", HeimdallPanelMessage.OpSpawnInfo, "spawn=none" },
            new[] { "Faction", HeimdallPanelMessage.OpFaction, "inFaction=0" },
            new[] { "Server rules", HeimdallPanelMessage.OpRules, "" },
            new[] { "Backups", HeimdallPanelMessage.OpBackups, "backups=0;restore=1" },
            new[] { "Admin", HeimdallPanelMessage.OpAdminPlayers, "players=0;rank=admin" }
        })
        {
            var s = Open();
            ShowPage(s.Screen, Index(pages, spec[0]));
            s.Session.Sent.Clear();
            Deliver(s, Answer(spec[1], "ok", "", spec[2], 0, new string[0]));
            s.Screen.HarnessDraw();
            var content = ContentTexts();
            Check(s, "empty " + spec[0]);
            Snapshot("empty " + spec[0]);
            Lines.Add("empty " + spec[0] + ": " + string.Join(" | ", content.Select(t => t.Text)));
        }

        // Failed answers: the status line in plain words, never a code.
        foreach (var spec in new[]
        {
            new[] { HeimdallPanelMessage.OpGrids, "failed", "", "reason=no-character" },
            new[] { HeimdallPanelMessage.OpFix, "denied", "", "reason=rank-too-low" },
            new[] { HeimdallPanelMessage.OpFix, "cooldown", "", "reason=cooldown;cooldownSeconds=294" },
            new[] { HeimdallPanelMessage.OpSpawn, "timeout", "", "" },
            new[] { HeimdallPanelMessage.OpKitClaim, "refused", "", "reason=not-invokable" },
            new[] { HeimdallPanelMessage.OpGames, "failed", "", "reason=no-arcade" },
            new[] { HeimdallPanelMessage.OpRestore, "failed", "Backup a-1 was not restored: a copy of that grid is still in the world.", "reason=copy-exists" },
            // L2-16's two refusals, with a real-length archive id (34 characters).
            new[] { HeimdallPanelMessage.OpRestore, "failed", "Backup a-55332d32c99f4c4de5dd9b7cad70294e was not restored. Ships fixed with Fix ship can only be restored by staff.", "reason=player-restore-fix-archive" },
            new[] { HeimdallPanelMessage.OpRestore, "failed", "Backup a-55332d32c99f4c4de5dd9b7cad70294e was not restored. This ship was taken apart or merged by its owner, so it can't be restored.", "reason=original-departed" },
            // L2-22's refusal (players ground at least 10% of the ship).
            new[] { HeimdallPanelMessage.OpRestore, "failed", "Backup a-55332d32c99f4c4de5dd9b7cad70294e was not restored. This ship was taken apart by a player, so only staff can restore it.", "reason=player-removal" }
        })
        {
            var s = Open();
            Deliver(s, Answer(spec[0], spec[1], spec[2], spec[3], 0, new string[0]));
            s.Screen.HarnessDraw();
            var status = Recorder.Texts.Where(t => t.Y > StatusTop && t.X > Left + SidebarWidth).Select(t => t.Text).ToList();
            Lines.Add("error " + spec[0] + "/" + spec[1] + ": " + string.Join(" | ", status));
            foreach (var t in Recorder.Texts.Where(t => t.Y > StatusTop && t.X > Left + SidebarWidth))
            {
                // L2-16: a refusal must be read to its end; a long one wraps, never "...".
                if (t.Text.EndsWith("..."))
                {
                    Problems.Add("error " + spec[0] + "/" + spec[1] + ": the status line is cut: \"" + t.Text + "\"");
                }

                if (t.Y + t.Scale * HeimdallPanelText.LineHeight > Top + Height + 0.001f)
                {
                    Problems.Add("error " + spec[0] + "/" + spec[1] + ": \"" + t.Text + "\" runs below the panel");
                }
            }

            foreach (var text in status)
            {
                if (text.Contains("(" + spec[1] + ")") || text.Contains("reason=") || text.Contains("-low") || text.Contains("not-invokable") || text.Contains("no-arcade"))
                {
                    Problems.Add("error " + spec[0] + "/" + spec[1] + ": a code in the status line: \"" + text + "\"");
                }
            }

            Check(s, "error " + spec[0] + "/" + spec[1]);
        }

        // Stress: every page again with each name-like cell and meta value made long and wide.
        _stress = true;
        for (var page = 0; page < pages.Length; page++)
        {
            var s = Open();
            ShowPage(s.Screen, page);
            Settle(s);
            Check(s, "stress " + pages[page]);
            Snapshot("stress " + pages[page]);
            var drawn = Recorder.Texts.Where(t => t.X > Left + SidebarWidth).ToList();
            _stressTexts += drawn.Count;
            _stressCut += drawn.Count(t => t.Text.EndsWith("...", StringComparison.Ordinal));
            _stressLong += drawn.Count(t => t.Text.StartsWith("Wide", StringComparison.Ordinal) || t.Text.Contains("Wide Mmmm"));
        }

        Notes.Add("stress pass: " + _stressTexts + " texts drawn, " + _stressLong + " with the long name, " + _stressCut + " cut to fit");
        if (_stressCut == 0 || _stressLong == 0)
        {
            Problems.Add("the stress pass drew no long names (it is not testing anything)");
        }

        {
            var s = Open();
            ClickFirst(s, HeimdallPanelMessage.OpProfile);
            Settle(s);
            Check(s, "stress My grids > Profile");
            var s2 = Open();
            ShowPage(s2.Screen, Index(pages, "Admin"));
            Settle(s2);
            ClickFirst(s2, HeimdallPanelMessage.OpAdminGrids);
            Settle(s2);
            Check(s2, "stress Admin > player's grids");
            foreach (var spec in new[] { new[] { "My grids", HeimdallPanelMessage.OpFix }, new[] { "Backups", HeimdallPanelMessage.OpRestore }, new[] { "Kits", HeimdallPanelMessage.OpKitClaim }, new[] { "Admin", HeimdallPanelMessage.OpAdminGoto } })
            {
                var q = Open();
                ShowPage(q.Screen, Index(pages, spec[0]));
                Settle(q);
                if (ClickFirst(q, spec[1], true))
                {
                    q.Screen.HarnessDraw();
                    Check(q, "stress confirm " + spec[1]);
                }
            }
        }

        _stress = false;

        // L7-08: features off or not running on this server. The page says so in its body,
        // in plain words, and offers no action button that would only fail.
        foreach (var spec in new[]
        {
            new[] { "Kits", HeimdallPanelMessage.OpKits, "Kits are not running on this server.", "no-kits" },
            new[] { "Games", HeimdallPanelMessage.OpGames, "The arcade is not running on this server.", "no-arcade" },
            new[] { "Backups", HeimdallPanelMessage.OpBackups, "Backups are not running on this server.", "no-backups" },
            new[] { "Block limits", HeimdallPanelMessage.OpLimits, "", "failed" },
            new[] { "Server rules", HeimdallPanelMessage.OpRules, "", "failed" }
        })
        {
            var s = Open();
            ShowPage(s.Screen, Index(pages, spec[0]));
            s.Session.Sent.Clear();
            Deliver(s, Answer(spec[1], "failed", spec[2], "reason=" + spec[3], 0, new string[0]));
            s.Screen.HarnessDraw();
            var body = ContentTexts().Select(t => t.Text).ToList();
            var expected = spec[2].Length > 0 ? spec[2] : "That did not work. Try again, or ask an admin.";
            if (!body.Any(t => expected.StartsWith(t.TrimEnd('.'), StringComparison.Ordinal) || t == expected))
            {
                Problems.Add("off " + spec[0] + ": the page body does not say \"" + expected + "\" (" + string.Join(" | ", body) + ")");
            }

            var buttons = (System.Collections.IList)Field(s.Screen, "_buttons");
            foreach (var button in buttons)
            {
                var op = (string)button.GetType().GetField("Op").GetValue(button);
                if (op != "close" && op != "page" && op != "tutorial" && op != spec[1])
                {
                    Problems.Add("off " + spec[0] + ": a button (" + op + ") is offered for a feature that is off");
                }
            }

            Check(s, "off " + spec[0]);
            Snapshot("off " + spec[0]);
            Lines.Add("off " + spec[0] + ": " + string.Join(" | ", body));
        }

        // Fix ship on, but no Backup plugin here: the server says fix=0, so no Fix button.
        {
            var s = Open();
            var grids = HeimdallPanelPreview.Answer(HeimdallPanelMessage.OpGrids, new string[0]);
            Deliver(s, Answer(HeimdallPanelMessage.OpGrids, "ok", "", grids.Meta.Replace("fix=1", "fix=0"), grids.Columns, grids.Cells));
            s.Screen.HarnessDraw();
            var labels = Recorder.Texts.Select(t => t.Text).ToList();
            if (labels.Contains("Fix"))
            {
                Problems.Add("fix=0: the Fix button is still drawn");
            }
        }

        // Long names everywhere: they must be cut to fit, not run over.
        {
            var s = Open();
            var name = "The Extremely Long Named Heavy Mining Carrier Mk IV Deluxe";
            Deliver(s, Answer(HeimdallPanelMessage.OpGrids, "ok", "", "grids=1;shown=1;blocks=99999;pcu=999999;pcuLimit=1000000;fix=1;games=1;rank=admin", 10,
                new[] { "1", name, "99999", "999999", "123456", "0", "1", "0", "0", "1" }));
            s.Screen.HarnessDraw();
            Check(s, "long My grids");
            var s2 = Open();
            ShowPage(s2.Screen, Index(pages, "Admin"));
            s2.Session.Sent.Clear();
            Deliver(s2, Answer(HeimdallPanelMessage.OpAdminPlayers, "ok", "", "players=1;rank=admin", 9,
                new[] { "76561198000000001", "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW", "WWWWWWWW", "123456", "Very Long Seat Name On A Large Ship", "1", "99", "99999", "999999" }));
            s2.Screen.HarnessDraw();
            Check(s2, "long Admin players");
        }

        WelcomeAndTour(pages);
        StaffTools(pages);
        GamesPlay(pages);

        WriteSnapshots(Path.Combine(outDir, "snapshots"));
        Lines.Insert(0, "frames=" + _frames + " problems=" + Problems.Count);
        Lines.Add(string.Empty);
        Lines.Add("text sizes (line height in pixels, 1080p / 720p):");
        foreach (var pair in Scales.OrderBy(p => p.Key))
        {
            var h = pair.Key * HeimdallPanelText.LineHeight;
            Lines.Add(string.Format(CultureInfo.InvariantCulture, "  scale {0:0.00}: {1,4:0.0} px / {2,4:0.0} px  ({3} texts)", pair.Key, h * 1080, h * 720, pair.Value));
        }

        Lines.Add(string.Empty);
        Lines.AddRange(Notes);
        Lines.Add(string.Empty);
        Lines.AddRange(Problems.Select(p => "PROBLEM " + p));
        File.WriteAllLines(Path.Combine(outDir, "panel-layout.txt"), Lines);
        foreach (var line in Lines)
        {
            Console.WriteLine(line);
        }

        Console.WriteLine(Problems.Count == 0 ? "LAYOUT PASS" : "LAYOUT FAIL " + Problems.Count);
        return Problems.Count == 0 ? 0 : 1;
    }

    private sealed class State
    {
        public HeimdallPanelScreen Screen;
        public HeimdallPanelSession Session;
    }

    private static State Open()
    {
        MyAPIGateway.Input = new StubInput();
        MyScreenSpace.Cursor = null;
        var session = new HeimdallPanelSession();
        var screen = new HeimdallPanelScreen(session);
        screen.HarnessOpen();
        var s = new State { Screen = screen, Session = session };
        // The screen opens on My grids and asks for it (HeimdallPanelSession.Open does in the game).
        session.Send(HeimdallPanelMessage.OpGrids, new string[0]);
        Settle(s);
        return s;
    }

    /// <summary>Answer everything sent, drawing between answers, until quiet.</summary>
    private static void Settle(State s)
    {
        for (var round = 0; round < 8; round++)
        {
            s.Screen.HarnessDraw();
            _frames++;
            if (s.Session.Sent.Count == 0)
            {
                return;
            }

            while (s.Session.Sent.Count > 0)
            {
                var item = s.Session.Sent.Dequeue();
                var answer = HeimdallPanelPreview.Answer(item.Key, item.Value);
                Deliver(s, _stress ? Stress(answer) : answer);
            }
        }
    }

    private sealed class Frame
    {
        /// <summary>Also rendered at 1200x800 and 360x640 (the 0.2.0 Welcome page and tour).</summary>
        public bool Extra;
        public string Name;
        public List<DrawnRect> Rects;
        public List<DrawnText> Texts;
    }

    private static readonly List<Frame> Frames = new List<Frame>();

    /// <summary>Keep the frame just drawn; WriteSnapshots renders it at 1920x1080 and 1280x720.</summary>
    private static void Snapshot(string name, bool extra = false)
    {
        Frames.Add(new Frame { Name = name, Extra = extra, Rects = Recorder.Rects.ToList(), Texts = Recorder.Texts.ToList() });
    }

    /// <summary>
    /// PNGs of every kept frame at both resolutions: the 4:3 safe GUI box centred on a 16:9 screen,
    /// boxes as drawn, each text squeezed to the White font's measured width (the letters are a stand-in font).
    /// </summary>
    private static void WriteSnapshots(string dir)
    {
        Directory.CreateDirectory(dir);
        var index = new List<string>();
        var n = 0;
        foreach (var frame in Frames)
        {
            n++;
            var sizes = frame.Extra ? new[] { new[] { 1920, 1080 }, new[] { 1280, 720 }, new[] { 1200, 800 }, new[] { 360, 640 } } : new[] { new[] { 1920, 1080 }, new[] { 1280, 720 } };
            foreach (var size in sizes)
            {
                float w = size[0], h0 = size[1];
                // The 4:3 safe GUI box: full height on a wide screen; full width (and centred) on a narrow or tall one.
                var box = w / h0 >= 4f / 3f ? h0 * 4f / 3f : w;
                var h = box * 3f / 4f;
                var x0 = (w - box) / 2f;
                var y0 = (h0 - h) / 2f;
                using (var bitmap = new System.Drawing.Bitmap(size[0], size[1]))
                using (var g = System.Drawing.Graphics.FromImage(bitmap))
                {
                    g.TextRenderingHint = System.Drawing.Text.TextRenderingHint.AntiAliasGridFit;
                    g.Clear(System.Drawing.Color.FromArgb(27, 42, 51));
                    var items = Recorder.Rects.Take(0).Select(r => (object)r).ToList();
                    items.AddRange(frame.Rects);
                    items.AddRange(frame.Texts);
                    foreach (var item in items.OrderBy(o => o is DrawnRect ? ((DrawnRect)o).Order : ((DrawnText)o).Order))
                    {
                        var r = item as DrawnRect;
                        if (r != null)
                        {
                            using (var brush = new System.Drawing.SolidBrush(System.Drawing.Color.FromArgb(r.Color.A, r.Color.R, r.Color.G, r.Color.B)))
                            {
                                g.FillRectangle(brush, x0 + r.X * box, y0 + r.Y * h, Math.Max(1f, r.W * box), Math.Max(1f, r.H * h));
                            }

                            continue;
                        }

                        var t = (DrawnText)item;
                        if (string.IsNullOrEmpty(t.Text))
                        {
                            continue;
                        }

                        var px = t.Scale * HeimdallPanelText.LineHeight * h;
                        var target = HeimdallPanelText.Width(t.Text, t.Scale) * box;
                        using (var font = new System.Drawing.Font("Segoe UI", Math.Max(4f, px * 0.62f), System.Drawing.GraphicsUnit.Pixel))
                        using (var brush = new System.Drawing.SolidBrush(System.Drawing.Color.FromArgb(t.Color.A, t.Color.R, t.Color.G, t.Color.B)))
                        {
                            var natural = g.MeasureString(t.Text, font, int.MaxValue, System.Drawing.StringFormat.GenericTypographic).Width;
                            var state = g.Save();
                            g.TranslateTransform(x0 + Start(t) * box, y0 + t.Y * h + px * 0.12f);
                            g.ScaleTransform(natural > 0 ? target / natural : 1f, 1f);
                            g.DrawString(t.Text, font, brush, 0, 0, System.Drawing.StringFormat.GenericTypographic);
                            g.Restore(state);
                        }
                    }

                    var file = n.ToString("000") + "-" + (frame.Extra && (size[0] == 1200 || size[0] == 360) ? size[0] + "x" + size[1] : size[1] + "p") + ".png";
                    bitmap.Save(Path.Combine(dir, file), System.Drawing.Imaging.ImageFormat.Png);
                    index.Add(file + "  " + frame.Name + " (" + size[0] + "x" + size[1] + ")");
                }
            }
        }

        File.WriteAllLines(Path.Combine(dir, "index.txt"), index);
        Notes.Add("snapshots: " + index.Count + " PNGs in " + dir + " (index.txt)");
    }

    private static bool _stress;
    private static int _stressTexts, _stressCut, _stressLong;
    private const string Long = "Wide Mmmm Name Wwww Of The Mighty Heavy Carrier Mk IV";
    private static readonly string[] LongMetaKeys = { "name", "tag", "faction", "role", "seat", "owner" };

    /// <summary>Codes and numbers stay; anything that reads as a name becomes long and wide.</summary>
    // ---- 0.2.0: the Welcome page and the tour ---------------------------------

    private const float CardTop = Top + Height - 0.17f;

    private static List<string> Drawn()
    {
        return Recorder.Texts.Where(t => !string.IsNullOrEmpty(t.Text)).Select(t => t.Text).ToList();
    }

    private static List<string> LiveOps(State s)
    {
        var buttons = (System.Collections.IList)Field(s.Screen, "_buttons");
        var ops = new List<string>();
        foreach (var button in buttons)
        {
            ops.Add((string)button.GetType().GetField("Op").GetValue(button));
        }

        return ops;
    }

    /// <summary>With the tour card up, no page text may reach under it (the engine may draw text above sprites).</summary>
    private static void CheckCover(State s, string scenario)
    {
        foreach (var t in Recorder.Texts.Where(t => !string.IsNullOrEmpty(t.Text) && t.X >= Left + SidebarWidth && t.Order < FirstCardOrder()))
        {
            if (t.Y + t.Scale * HeimdallPanelText.LineHeight > CardTop + 0.0005f)
            {
                Problems.Add(scenario + ": page text \"" + t.Text + "\" reaches under the tour card");
            }
        }
    }

    /// <summary>The card is the last thing drawn: its background is the last Surface rect as wide as the content.</summary>
    private static int FirstCardOrder()
    {
        var card = Recorder.Rects.Where(r => Math.Abs(r.Y - CardTop) < 0.0005f && r.W > Width - SidebarWidth - 0.01f).OrderBy(r => r.Order).FirstOrDefault();
        return card == null ? int.MaxValue : card.Order;
    }

    /// <summary>
    /// L7-13: the staff tools with the preview's admin caps. The Admin page with its
    /// server tools and Tools buttons, a player's tools, every form, the confirm
    /// question, typing in a field (the spike's text path), the item search, and
    /// Esc stepping back one level at a time.
    /// </summary>
    private static void StaffTools(string[] pages)
    {
        var s = Open();
        ShowPage(s.Screen, Index(pages, "Admin"));
        Settle(s);
        Check(s, "staff Admin");
        Snapshot("staff Admin - server tools and Tools buttons");
        var drawn = Recorder.Texts.Select(t => t.Text).ToList();
        foreach (var want in new[] { "SERVER TOOLS", "Say", "Save", "Events start", "Tools" })
        {
            if (!drawn.Contains(want))
            {
                Problems.Add("staff Admin: \"" + want + "\" is not drawn in full");
            }
        }

        if (!ClickFirst(s, "staff-tools"))
        {
            Problems.Add("staff Admin: no Tools button");
            return;
        }

        Settle(s);
        Check(s, "staff tools for a player");
        Snapshot("staff tools - Sample pilot");
        drawn = Recorder.Texts.Select(t => t.Text).ToList();
        foreach (var want in new[] { "Tools for Sample pilot", "MODERATION", "Kick", "Ban", "Mute", "GRIDS", "Stop grid", "Delete grid", "PLAYERS", "Teleport", "Give", "Promote" })
        {
            if (!drawn.Contains(want))
            {
                Problems.Add("staff tools: \"" + want + "\" is not drawn in full");
            }
        }

        // Every player tool's form, from the tools view.
        foreach (var name in new[] { "kick", "ban", "mute", "tp", "give", "promote", "grids.stop", "grids.delete" })
        {
            var f = Open();
            ShowPage(f.Screen, Index(pages, "Admin"));
            Settle(f);
            ClickFirst(f, "staff-tools");
            Settle(f);
            if (!ClickArg(f, "staff-open", name))
            {
                Problems.Add("staff tools: no " + name + " button");
                continue;
            }

            Settle(f);
            Check(f, "staff form " + name);
            Snapshot("staff form " + name);
            if (name == "kick" || name == "grids.delete")
            {
                if (name == "grids.delete" && !ClickArg(f, "staff-set", "entity"))
                {
                    Problems.Add("staff form grids.delete: the player's grids are not offered");
                }

                ClickFirst(f, "staff-run");
                f.Screen.HarnessDraw();
                Check(f, "staff confirm " + name);
                Snapshot("staff confirm " + name);
                var question = Recorder.Texts.Select(t => t.Text).FirstOrDefault(t => t.EndsWith("?", StringComparison.Ordinal) || t.Contains("? "));
                if (question == null || !Recorder.Texts.Any(t => t.Text == "Confirm"))
                {
                    Problems.Add("staff confirm " + name + ": no question in the confirm bar");
                }

                Lines.Add("staff confirm " + name + ": " + question);
                f.Screen.HarnessEscape();
                f.Screen.HarnessDraw();
                if (Recorder.Texts.Any(t => t.Text == "Confirm") || f.Screen.Closed || Field(f.Screen, "_form") == null)
                {
                    Problems.Add("staff confirm " + name + ": Esc should cancel the question and keep the form");
                }
            }
        }

        // The spike's path: typed characters reach the focused field; quotes are refused; Backspace deletes.
        {
            var f = Open();
            ShowPage(f.Screen, Index(pages, "Admin"));
            Settle(f);
            ClickFirst(f, "staff-tools");
            Settle(f);
            ClickArg(f, "staff-open", "kick");
            Settle(f);
            Type(f, "Spam \"links\"x");
            MyAPIGateway.Input = new StubInput();
            MyAPIGateway.Input.Held.Add(MyKeys.Back);
            f.Screen.HarnessInput();
            MyAPIGateway.Input = new StubInput();
            f.Screen.HarnessDraw();
            var values = (Dictionary<string, string>)Field(f.Screen, "_formValues");
            string reason;
            values.TryGetValue("reason", out reason);
            Lines.Add("staff typing: reason=\"" + reason + "\"");
            if (reason != "Spam links")
            {
                Problems.Add("staff typing: the reason field holds \"" + reason + "\", not \"Spam links\" (typed, quotes refused, one Backspace)");
            }

            Check(f, "staff form kick typed");
            Snapshot("staff form kick - typed reason");
            // Tab while typing moves between fields, never to another page.
            Key(f, MyKeys.Tab, false);
            if (Page(f.Screen) != Index(pages, "Admin") || Field(f.Screen, "_form") == null)
            {
                Problems.Add("staff typing: Tab left the form");
            }

            // Esc: out of the field, then the form, then the tools, then the panel closes.
            var steps = new List<string>();
            for (var i = 0; i < 4 && !f.Screen.Closed; i++)
            {
                f.Screen.HarnessEscape();
                f.Screen.HarnessDraw();
                steps.Add((Field(f.Screen, "_focus") != null ? "field" : Field(f.Screen, "_form") != null ? "form" : Field(f.Screen, "_toolsSteam") != null ? "tools" : "list") + (f.Screen.Closed ? ",closed" : string.Empty));
            }

            Lines.Add("staff Esc: " + string.Join(" > ", steps));
            if (string.Join(" > ", steps) != "form > tools > list > list,closed")
            {
                Problems.Add("staff Esc should step back field, form, tools, then close: " + string.Join(" > ", steps));
            }
        }

        // Give: the owner's list, then "Search all items".
        {
            var f = Open();
            ShowPage(f.Screen, Index(pages, "Admin"));
            Settle(f);
            ClickFirst(f, "staff-tools");
            Settle(f);
            ClickArg(f, "staff-open", "give");
            Settle(f);
            ClickArg(f, "staff-page", "next");
            f.Screen.HarnessDraw();
            Check(f, "staff form give page 2");
            Snapshot("staff form give - owner's list page 2");
            ClickFirst(f, "staff-search");
            Type(f, "plat");
            MyAPIGateway.Input = new StubInput();
            MyAPIGateway.Input.NewKeys.Add(MyKeys.Enter);
            f.Screen.HarnessInput();
            MyAPIGateway.Input = new StubInput();
            Settle(f);
            Check(f, "staff form give search");
            Snapshot("staff form give - search all items");
            drawn = Recorder.Texts.Select(t => t.Text).ToList();
            if (!drawn.Contains("Platinum Ingot") || !drawn.Contains("Platinum Ore") || !drawn.Contains("Steel Plate"))
            {
                Problems.Add("staff give search: the results for \"plat\" are not drawn (" + string.Join(" | ", drawn.Where(t => t.Contains("lat"))) + ")");
            }
        }

        // A server tool's form (say: typed text only).
        {
            var f = Open();
            ShowPage(f.Screen, Index(pages, "Admin"));
            Settle(f);
            ClickArg(f, "staff-open", "say");
            Settle(f);
            Check(f, "staff form say");
            Snapshot("staff form say");
        }
    }

    private static void Type(State s, string text)
    {
        MyAPIGateway.Input = new StubInput();
        MyAPIGateway.Input.Typed.AddRange(text.ToCharArray());
        s.Screen.HarnessInput();
        MyAPIGateway.Input = new StubInput();
        s.Screen.HarnessDraw();
    }

    /// <summary>Click the first button with this op and first argument.</summary>
    private static bool ClickArg(State s, string op, string arg)
    {
        s.Screen.HarnessDraw();
        var buttons = (System.Collections.IList)Field(s.Screen, "_buttons");
        foreach (var button in buttons)
        {
            if ((string)button.GetType().GetField("Op").GetValue(button) != op || (string)button.GetType().GetField("Arg").GetValue(button) != arg)
            {
                continue;
            }

            var min = (VRageMath.Vector2)button.GetType().GetField("Min").GetValue(button);
            var max = (VRageMath.Vector2)button.GetType().GetField("Max").GetValue(button);
            MyScreenSpace.Cursor = new VRageMath.Vector2((min.X + max.X) / 2f, (min.Y + max.Y) / 2f);
            MyAPIGateway.Input = new StubInput { Click = true };
            s.Screen.HarnessInput();
            MyAPIGateway.Input = new StubInput();
            MyScreenSpace.Cursor = null;
            return true;
        }

        return false;
    }

    /// <summary>
    /// L7-14: every game listed a page at a time, every turn-based play view, typing in a view's
    /// box, a game with only L8's chat usage, and Esc stepping back out of a view.
    /// </summary>
    private static void GamesPlay(string[] pages)
    {
        var s = Open();
        ShowPage(s.Screen, Index(pages, "Games"));
        Settle(s);
        if (!ClickArg(s, "games-page", "next"))
        {
            Problems.Add("games: no Next button with 10 games");
            return;
        }

        s.Screen.HarnessDraw();
        Check(s, "games page 2");
        Snapshot("games - list page 2");
        var drawn = Recorder.Texts.Select(t => t.Text).ToList();
        if (!drawn.Contains("Drone Derby") || !drawn.Any(t => t.StartsWith("Page 2 of 2", StringComparison.Ordinal)))
        {
            Problems.Add("games page 2: the last games or the page count are not drawn (" + string.Join(" | ", drawn.Where(t => t.Contains("Page") || t.Contains("Derby"))) + ")");
        }

        foreach (var id in new[] { "blackjack", "hanoi", "mines", "ore_reels", "derby", "snake" })
        {
            var g = Open();
            ShowPage(g.Screen, Index(pages, "Games"));
            Settle(g);
            if (!ClickArg(g, "game-open", id))
            {
                ClickArg(g, "games-page", "next");
                if (!ClickArg(g, "game-open", id))
                {
                    Problems.Add("games: no Play button for " + id);
                    continue;
                }
            }

            Settle(g);
            Check(g, "game view " + id);
            Snapshot("game view " + id);
            if (id == "blackjack")
            {
                ClickArg(g, "game-act", "0");
                Settle(g);
                Check(g, "game view blackjack dealt");
                Snapshot("game view blackjack - after Deal");
                if (!Recorder.Texts.Any(t => t.Text.StartsWith("> !arcade blackjack 10", StringComparison.Ordinal)))
                {
                    Problems.Add("game view blackjack: Deal did not send !arcade blackjack 10 (" + string.Join(" | ", Recorder.Texts.Where(t => t.Text.StartsWith(">")).Select(t => t.Text)) + ")");
                }
            }

            if (id == "mines")
            {
                ClickFirst(g, "game-focus");
                Type(g, "E5");
                MyAPIGateway.Input = new StubInput();
                MyAPIGateway.Input.NewKeys.Add(MyKeys.Enter);
                g.Screen.HarnessInput();
                MyAPIGateway.Input = new StubInput();
                Settle(g);
                Check(g, "game view mines opened a cell");
                Snapshot("game view mines - Open E5 by Enter");
                if (!Recorder.Texts.Any(t => t.Text == "> !arcade mines open E5"))
                {
                    Problems.Add("game view mines: typing E5 and Enter did not send !arcade mines open E5");
                }

                // Esc: out of the box, then out of the view; the panel stays open.
                g.Screen.HarnessEscape();
                var inView = Field(g.Screen, "_gameView") != null;
                g.Screen.HarnessEscape();
                var closedView = Field(g.Screen, "_gameView") == null;
                if (!inView || !closedView || g.Screen.Closed)
                {
                    Problems.Add("game view mines: Esc should leave the box, then the view (inView=" + inView + ", closedView=" + closedView + ", closed=" + g.Screen.Closed + ")");
                }
            }

            if (id == "derby" && !Recorder.Texts.Any(t => t.Text.Contains("!arcade derby join")))
            {
                Problems.Add("game view derby: L8's chat usage is not shown");
            }
        }
        // L7-14 part 2: each real-time game playing on the panel's screen, then a scored result.
        foreach (var id in new[] { "snake", "tower_drop", "uranium_rush" })
        {
            var g = Open();
            ShowPage(g.Screen, Index(pages, "Games"));
            Settle(g);
            if (!ClickArg(g, "game-open", id))
            {
                ClickArg(g, "games-page", "next");
                ClickArg(g, "game-open", id);
            }

            Settle(g);
            Check(g, "run card " + id);
            Snapshot("run card " + id);
            ClickFirst(g, "run-start");
            Settle(g);
            if ((string)Field(g.Screen, "_runPhase") != "playing")
            {
                Problems.Add("run " + id + ": Start did not begin a run (phase " + Field(g.Screen, "_runPhase") + ")");
                continue;
            }

            // Let the sample run play for a moment of real time, with some input.
            var until = DateTime.UtcNow.AddMilliseconds(700);
            while (DateTime.UtcNow < until)
            {
                MyAPIGateway.Input = new StubInput();
                if (id == "snake")
                {
                    // Tower Drop gets no input here: a drop on every frame would miss and end the run at once.
                    MyAPIGateway.Input.NewKeys.Add(MyKeys.Down);
                }
                g.Screen.HarnessInput();
                g.Screen.HarnessDraw();
            }

            MyAPIGateway.Input = new StubInput();
            g.Screen.HarnessDraw();
            Check(g, "run playing " + id);
            Snapshot("run playing " + id);
            var run = Field(g.Screen, "_run");
            if (run == null || (int)run.GetType().GetProperty("TickCount").GetValue(run, null) < 20)
            {
                Problems.Add("run " + id + ": the game did not advance with real time");
            }

            // Esc leaves the run unscored and keeps the panel open.
            g.Screen.HarnessEscape();
            if ((string)Field(g.Screen, "_runPhase") != "idle" || g.Screen.Closed)
            {
                Problems.Add("run " + id + ": Esc should leave the run (phase " + Field(g.Screen, "_runPhase") + ", closed " + g.Screen.Closed + ")");
            }
        }

        {
            var g = Open();
            ShowPage(g.Screen, Index(pages, "Games"));
            Settle(g);
            ClickArg(g, "game-open", "snake");
            Settle(g);
            Deliver(g, Answer(HeimdallPanelMessage.OpGamesFinish, "ok", "Scored 30 in Snake.", "state=verified;reason=;score=30;ticks=1200;best=50;flags=fast-reactions;counted=0;game=snake", 0, new string[0]));
            g.Screen.HarnessDraw();
            Check(g, "run result snake");
            Snapshot("run result snake - verified and flagged");
            var shownTexts = Recorder.Texts.Select(t => t.Text).ToList();
            if (!shownTexts.Contains("30") || !shownTexts.Any(t => t.StartsWith("Flagged for the owner", StringComparison.Ordinal)) || !shownTexts.Contains("Play again"))
            {
                Problems.Add("run result: score, flags or Play again not drawn (" + string.Join(" | ", shownTexts) + ")");
            }
        }
    }

    private static void WelcomeAndTour(string[] pages)
    {
        var welcome = Index(pages, "Welcome");

        // The Welcome page with the server's offer (the preview answers as on a first join).
        {
            var s = Open();
            ShowPage(s.Screen, welcome);
            Settle(s);
            Check(s, "welcome offer");
            CheckCover(s, "welcome offer");
            Snapshot("welcome - offer", true);
            var drawn = Drawn();
            foreach (var want in new[] { "Welcome", "WELCOME AND RULES", "New here?", "Start tour", "Skip", "Don't show again", "Tutorial" })
            {
                if (!drawn.Contains(want))
                {
                    Problems.Add("welcome offer: \"" + want + "\" is not drawn");
                }
            }

            var sidebar = Recorder.Texts.Where(t => t.X < Left + SidebarWidth && t.Y > Top + 0.06f && Array.IndexOf(pages, t.Text) >= 0).OrderBy(t => t.Y).Select(t => t.Text).ToList();
            if (sidebar.Count == 0 || sidebar[0] != "Welcome")
            {
                Problems.Add("welcome: Welcome should be first in the sidebar: " + string.Join(", ", sidebar));
            }

            Lines.Add("welcome sidebar: " + string.Join(" | ", sidebar));

            // Skip: the offer goes, nothing is recorded (it comes back on the next join).
            s.Session.SentOps.Clear();
            ClickFirst(s, "tour-skip");
            s.Screen.HarnessDraw();
            if (Drawn().Contains("New here?") || s.Session.SentOps.Contains(HeimdallPanelMessage.OpTour))
            {
                Problems.Add("welcome Skip: the offer should close and record nothing (sent: " + string.Join(",", s.Session.SentOps) + ")");
            }

            Check(s, "welcome after Skip");
            Snapshot("welcome - after Skip", true);
        }

        // Don't show again on the offer: recorded as never.
        {
            var s = Open();
            ShowPage(s.Screen, welcome);
            Settle(s);
            s.Session.Sent.Clear();
            ClickFirst(s, "tour-never");
            var sent = s.Session.Sent.ToList();
            if (sent.Count != 1 || sent[0].Key != HeimdallPanelMessage.OpTour || sent[0].Value.Length != 1 || sent[0].Value[0] != "never")
            {
                Problems.Add("welcome Don't show again: should send welcome.tour never once (sent: " + string.Join(",", sent.Select(p => p.Key + " " + string.Join(" ", p.Value))) + ")");
            }

            Settle(s);
            Check(s, "welcome after Don't show again");
        }

        // The offered tour, start to finish: every step on its page, the card over the status line, page buttons not live.
        {
            var s = Open();
            ShowPage(s.Screen, welcome);
            Settle(s);
            ClickFirst(s, "tour-start");
            Settle(s);
            var steps = ((System.Collections.IList)Field(s.Screen, "_tour")).Count;
            var seen = new List<string>();
            for (var i = 0; i < steps; i++)
            {
                Settle(s);
                var page = pages[Page(s.Screen)];
                seen.Add(page);
                var scenario = "tour " + (i + 1) + " " + page;
                Check(s, scenario);
                CheckCover(s, scenario);
                Snapshot(scenario, true);
                var drawn = Drawn();
                var title = "Tour " + (i + 1) + " of " + steps + ": ";
                if (!drawn.Any(t => t.StartsWith(title, StringComparison.Ordinal)))
                {
                    Problems.Add(scenario + ": no \"" + title + "...\" title");
                }

                var last = i == steps - 1;
                if (!drawn.Contains(last ? "Finish" : "Next") || i > 0 && !drawn.Contains("Back") || !drawn.Contains("Skip") || !drawn.Contains("Don't show again"))
                {
                    Problems.Add(scenario + ": the card's buttons are wrong: " + string.Join(", ", drawn.Where(t => t == "Next" || t == "Finish" || t == "Back" || t == "Skip" || t == "Don't show again" || t == "End tour")));
                }

                var live = LiveOps(s).Where(o => !o.StartsWith("tour-", StringComparison.Ordinal) && o != "close").ToList();
                if (live.Count > 0)
                {
                    Problems.Add(scenario + ": page buttons are live during the tour: " + string.Join(", ", live));
                }

                if (i == steps - 1)
                {
                    s.Session.Sent.Clear();
                }

                ClickFirst(s, "tour-next");
            }

            Lines.Add("tour (staff, Games on): " + string.Join(" > ", seen));
            var want = new[] { "Welcome", "My grids", "Kits", "Teleport", "Faction", "Server rules", "Backups", "Games" };
            if (!seen.SequenceEqual(want))
            {
                Problems.Add("tour: pages should be " + string.Join(", ", want) + " but were " + string.Join(", ", seen));
            }

            var finished = s.Session.Sent.ToList();
            if (!finished.Any(p => p.Key == HeimdallPanelMessage.OpTour && p.Value.Length == 1 && p.Value[0] == "done") || (int)Field(s.Screen, "_tourStep") != -1)
            {
                Problems.Add("tour Finish: should end the tour and send welcome.tour done (sent: " + string.Join(",", finished.Select(p => p.Key)) + ")");
            }

            Settle(s);
            Check(s, "tour finished");
            Snapshot("tour finished", true);
            if (!Drawn().Any(t => t.StartsWith("Tour finished", StringComparison.Ordinal) || t.StartsWith("Preview: the tour", StringComparison.Ordinal)))
            {
                Problems.Add("tour finished: the status line should say so");
            }
        }

        // A replay from the Tutorial button (a player, Games off): no Games step, End tour, nothing recorded; Esc ends it.
        {
            var s = Open();
            Deliver(s, Answer(HeimdallPanelMessage.OpGrids, "ok", "", "grids=0;games=0;rank=player", 0, new string[0]));
            s.Screen.HarnessDraw();
            s.Session.SentOps.Clear();
            ClickFirst(s, "tutorial");
            Settle(s);
            var steps = ((System.Collections.IList)Field(s.Screen, "_tour")).Count;
            var drawn = Drawn();
            Check(s, "tutorial replay");
            CheckCover(s, "tutorial replay");
            Snapshot("tutorial replay - player, Games off", true);
            if (steps != 7 || !drawn.Contains("End tour") || drawn.Contains("Don't show again") || drawn.Contains("Skip"))
            {
                Problems.Add("tutorial replay: 7 steps (no Games) with End tour and no Skip or Don't show again; got " + steps + " steps, " + string.Join(", ", drawn.Where(t => t == "End tour" || t == "Skip" || t == "Don't show again")));
            }

            ClickFirst(s, "tour-next");
            Settle(s);
            s.Screen.HarnessEscape();
            s.Screen.HarnessDraw();
            if ((int)Field(s.Screen, "_tourStep") != -1 || s.Screen.Closed || s.Session.SentOps.Contains(HeimdallPanelMessage.OpTour))
            {
                Problems.Add("tutorial replay: Esc should end the tour, keep the panel open and record nothing (closed=" + s.Screen.Closed + ", sent=" + string.Join(",", s.Session.SentOps) + ")");
            }
        }

        // Keyboard: Enter starts the offered tour, Tab and Shift+Tab move through it.
        {
            var s = Open();
            ShowPage(s.Screen, welcome);
            Settle(s);
            Key(s, MyKeys.Enter, false);
            var a = (int)Field(s.Screen, "_tourStep");
            Key(s, MyKeys.Tab, false);
            var b = (int)Field(s.Screen, "_tourStep");
            Key(s, MyKeys.Tab, true);
            var c = (int)Field(s.Screen, "_tourStep");
            if (a != 0 || b != 1 || c != 0)
            {
                Problems.Add("tour keys: Enter should start (0), Tab go on (1), Shift+Tab go back (0); got " + a + ", " + b + ", " + c);
            }
        }

        // Opened on join: the session hands the screen the server's answer.
        {
            var s = Open();
            s.Screen.ShowWelcome(HeimdallPanelPreview.Answer(HeimdallPanelMessage.OpWelcome, new string[0]));
            Settle(s);
            if (pages[Page(s.Screen)] != "Welcome" || !Drawn().Contains("New here?"))
            {
                Problems.Add("join: ShowWelcome should open on the Welcome page with the offer");
            }
        }

        // The owner wrote a lot (no tour to offer): every line fits, the page scrolls to its end.
        {
            var s = Open();
            ShowPage(s.Screen, welcome);
            s.Session.Sent.Clear();
            var cells = new List<string>();
            for (var i = 0; i < 6; i++)
            {
                cells.Add("motd");
                cells.Add(i == 2 ? string.Empty : "Wwww Mmmm message line " + i + " with a long run of words that has to wrap onto a second line in the panel at this width, and maybe a third one too.");
            }

            for (var i = 0; i < 40; i++)
            {
                cells.Add("motd");
                cells.Add((i + 1) + ". " + new string('W', 40) + " rule text that is long enough to wrap " + i);
            }

            Deliver(s, Answer(HeimdallPanelMessage.OpWelcome, "ok", "", "state=ready;open=0;tour=done;openOn=first;firstJoin=0;motdLines=46", 2, cells.ToArray()));
            s.Screen.HarnessDraw();
            Check(s, "welcome long");
            Snapshot("welcome - long text, no offer", true);
            if (Drawn().Contains("New here?"))
            {
                Problems.Add("welcome long: tour=done must not offer the tour");
            }

            Scroll(s, "welcome long");
        }

        // Nothing written, still loading, and not available.
        foreach (var spec in new[]
        {
            new[] { "ok", "The owner has not written a welcome message or rules yet.", "state=ready;open=0;tour=done", "The owner has not written a welcome message or rules yet." },
            new[] { "ok", "Loading the welcome message...", "state=loading;open=0;tour=done", "Loading the welcome message..." },
            new[] { "failed", "The welcome message is unavailable on this server.", "reason=welcome-unavailable", "The welcome message is unavailable on this server." }
        })
        {
            var s = Open();
            ShowPage(s.Screen, welcome);
            s.Session.Sent.Clear();
            Deliver(s, Answer(HeimdallPanelMessage.OpWelcome, spec[0], spec[1], spec[2], 0, new string[0]));
            s.Screen.HarnessDraw();
            Check(s, "welcome " + spec[2]);
            Snapshot("welcome - " + spec[2], true);
            if (!ContentTexts().Any(t => t.Text == spec[3]))
            {
                Problems.Add("welcome " + spec[2] + ": the page should say \"" + spec[3] + "\"");
            }
        }
    }

    private static PanelResponse Stress(PanelResponse r)
    {
        if (r.Op == HeimdallPanelMessage.OpKitIcon)
        {
            return r;
        }

        var cells = (r.Cells ?? new string[0]).Select(c => IsCode(c) ? c : Long).ToArray();
        var meta = HeimdallPanelMessage.ParseMeta(r.Meta);
        var parts = meta.Select(p => p.Key + "=" + (LongMetaKeys.Contains(p.Key) ? HeimdallPanelMessage.MetaValue(Long) : p.Value));
        return new PanelResponse { Op = r.Op, Status = r.Status, Text = r.Text, Meta = string.Join(";", parts), Columns = r.Columns, Cells = cells };
    }

    private static bool IsCode(string cell)
    {
        double number;
        if (string.IsNullOrEmpty(cell) || double.TryParse(cell, NumberStyles.Float, CultureInfo.InvariantCulture, out number))
        {
            return true;
        }

        // Lower-case words without spaces are codes (states, kinds, ids); MyObjectBuilder items too.
        return cell.Length <= 40 && cell.All(c => char.IsLower(c) || char.IsDigit(c) || c == '-' || c == '.' || c == '|' || c == '_')
            || cell.StartsWith("MyObjectBuilder_", StringComparison.Ordinal) || cell.StartsWith("a-", StringComparison.Ordinal);
    }

    private static void Deliver(State s, PanelResponse response)
    {
        s.Screen.Deliver(response);
    }

    private static PanelResponse Answer(string op, string status, string text, string meta, int columns, string[] cells)
    {
        return new PanelResponse { Op = op, Status = status, Text = text, Meta = meta, Columns = columns, Cells = cells };
    }

    private static int Index(string[] pages, string name)
    {
        return Array.IndexOf(pages, name);
    }

    private static object Field(object target, string name)
    {
        return target.GetType().GetField(name, BindingFlags.NonPublic | BindingFlags.Instance).GetValue(target);
    }

    private static int Page(HeimdallPanelScreen screen)
    {
        return (int)Field(screen, "_page");
    }

    private static void ShowPage(HeimdallPanelScreen screen, int page)
    {
        typeof(HeimdallPanelScreen).GetMethod("ShowPage", BindingFlags.NonPublic | BindingFlags.Instance).Invoke(screen, new object[] { page });
    }

    private static void Key(State s, MyKeys key, bool shift)
    {
        MyAPIGateway.Input = new StubInput { Shift = shift };
        MyAPIGateway.Input.NewKeys.Add(key);
        s.Screen.HarnessDraw();
        s.Screen.HarnessInput();
        MyAPIGateway.Input = new StubInput();
        Settle(s);
    }

    /// <summary>Click the first button with this op, through the screen's own input path.</summary>
    private static bool ClickFirst(State s, string op, bool questionOnly = false)
    {
        s.Screen.HarnessDraw();
        var buttons = (System.Collections.IList)Field(s.Screen, "_buttons");
        foreach (var button in buttons)
        {
            var bop = (string)button.GetType().GetField("Op").GetValue(button);
            if (bop != op)
            {
                continue;
            }

            if (questionOnly && op == HeimdallPanelMessage.OpKitClaim && (long)button.GetType().GetField("Price").GetValue(button) <= 0)
            {
                continue;
            }

            var min = (VRageMath.Vector2)button.GetType().GetField("Min").GetValue(button);
            var max = (VRageMath.Vector2)button.GetType().GetField("Max").GetValue(button);
            MyScreenSpace.Cursor = new VRageMath.Vector2((min.X + max.X) / 2f, (min.Y + max.Y) / 2f);
            MyAPIGateway.Input = new StubInput { Click = true };
            s.Screen.HarnessInput();
            MyAPIGateway.Input = new StubInput();
            MyScreenSpace.Cursor = null;
            return true;
        }

        return false;
    }

    private static void Scroll(State s, string scenario)
    {
        var rows = (int)Field(s.Screen, "_scrollRows");
        var visible = (int)Field(s.Screen, "_scrollVisible");
        if (rows <= visible)
        {
            return;
        }

        // The last screenful must draw too.
        for (var i = 0; i < rows; i++)
        {
            MyAPIGateway.Input = new StubInput { Wheel = -120 };
            s.Screen.HarnessInput();
        }

        MyAPIGateway.Input = new StubInput();
        s.Screen.HarnessDraw();
        Check(s, scenario + " (scrolled to the end)");
    }

    private static List<DrawnText> ContentTexts()
    {
        return Recorder.Texts.Where(t => t.X >= Left + SidebarWidth && t.Y > Top + 0.06f && t.Y < StatusTop).ToList();
    }

    private static float Start(DrawnText t)
    {
        return t.Centered ? t.X - Measure(t) / 2f : t.X;
    }

    private static float Measure(DrawnText t)
    {
        var w = HeimdallPanelText.Width(t.Text, t.Scale);
        return t.MaxWidth > 0f && t.MaxWidth < w ? t.MaxWidth : w;
    }

    private static void Check(State s, string scenario)
    {
        const float Slack = 0.002f;
        var texts = Recorder.Texts.Where(t => !string.IsNullOrEmpty(t.Text)).ToList();
        foreach (var t in texts)
        {
            int count;
            var key = (float)Math.Round(t.Scale, 2);
            Scales.TryGetValue(key, out count);
            Scales[key] = count + 1;
            var x0 = Start(t);
            var x1 = x0 + Measure(t);
            var raw = HeimdallPanelText.Width(t.Text, t.Scale);
            if (t.MaxWidth > 0f && t.MaxWidth < raw - 0.0005f)
            {
                Problems.Add(scenario + ": \"" + t.Text + "\" is wider than its maxWidth (the engine would cut it mid-letter); fit it first");
            }

            if (x1 > Left + Width - 0.004f)
            {
                Problems.Add(scenario + ": \"" + t.Text + "\" runs past the window (" + F(x1) + " > " + F(Left + Width - 0.004f) + ")");
            }

            if (t.Y + t.Scale * HeimdallPanelText.LineHeight > Top + Height + 0.001f)
            {
                Problems.Add(scenario + ": \"" + t.Text + "\" is below the window");
            }

            if (t.Y < StatusTop && t.Y + t.Scale * HeimdallPanelText.LineHeight > StatusTop + 0.004f && t.X > Left + SidebarWidth)
            {
                Problems.Add(scenario + ": \"" + t.Text + "\" runs into the status bar");
            }

            // The smallest box drawn before it that holds its start (cards, buttons, tiles, rows, sidebar).
            DrawnRect box = null;
            foreach (var r in Recorder.Rects)
            {
                if (r.Order > t.Order || r.W < 0.01f || r.H < 0.01f || r.W > Width - 0.01f)
                {
                    continue;
                }

                if (x0 + 0.0005f >= r.X && x0 < r.X + r.W && t.Y + 0.002f >= r.Y && t.Y + 0.002f < r.Y + r.H && (box == null || r.W * r.H < box.W * box.H))
                {
                    box = r;
                }
            }

            if (box != null && x1 > box.X + box.W + Slack)
            {
                Problems.Add(scenario + ": \"" + t.Text + "\" runs out of its box (" + F(x1) + " > " + F(box.X + box.W) + ")");
            }

            if (box == null && x0 < Left + SidebarWidth && x1 > Left + SidebarWidth - 0.004f && t.Y > Top + 0.06f)
            {
                Problems.Add(scenario + ": \"" + t.Text + "\" runs out of the sidebar");
            }
        }

        // Two texts on one line must not overlap.
        for (var i = 0; i < texts.Count; i++)
        {
            for (var j = i + 1; j < texts.Count; j++)
            {
                var a = texts[i];
                var b = texts[j];
                var ha = a.Scale * HeimdallPanelText.LineHeight;
                var hb = b.Scale * HeimdallPanelText.LineHeight;
                var vertical = Math.Min(a.Y + ha, b.Y + hb) - Math.Max(a.Y, b.Y);
                if (vertical < Math.Min(ha, hb) * 0.45f)
                {
                    continue;
                }

                var horizontal = Math.Min(Start(a) + Measure(a), Start(b) + Measure(b)) - Math.Max(Start(a), Start(b));
                if (horizontal > 0.003f)
                {
                    Problems.Add(scenario + ": \"" + a.Text + "\" overlaps \"" + b.Text + "\"");
                }
            }
        }
    }

    private static string F(float value)
    {
        return value.ToString("0.000", CultureInfo.InvariantCulture);
    }
}

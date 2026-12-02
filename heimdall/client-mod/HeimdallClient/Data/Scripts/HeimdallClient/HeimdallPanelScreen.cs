using System;
using System.Collections.Generic;
using Sandbox.ModAPI;
using VRage.Input;
using VRage.Utils;
using VRageMath;

namespace HeimdallClient
{
    /// <summary>
    /// The Heimdall player panel window: a native mod screen (MyModScreen, build
    /// 26815074) drawn with MyScreenSpaceSprite and MyScreenSpaceText. All
    /// positions are normalized screen coordinates (0..1). The look follows the
    /// desktop app: dark navy, cyan accent, left sidebar, stat cards, rows with
    /// buttons.
    ///
    /// Pages: My grids (L7-01/02), Block limits, Teleport, Faction, Server
    /// rules and Backups (L7-03), Kits (L7-04), Admin (L7-05, staff only),
    /// Games (L7-06, when the server turns it on). Every page shows only what
    /// the server answered; every button is a request the server checks again.
    ///
    /// L7-07: every text is fitted to the room it has (HeimdallPanelText, the
    /// White font's real widths), no text is smaller than scale 0.6 (11.5 px at
    /// 720p), and the keyboard works: Tab / Shift+Tab change page, Up, Down,
    /// Page Up and Page Down scroll, Enter confirms a question, and Esc cancels
    /// a question first and closes the panel second.
    /// </summary>
    public partial class HeimdallPanelScreen : MyModScreen
    {
        // Desktop app palette (heimdall/rust/desktop/ui).
        private static readonly Color Back = new Color(7, 19, 30, 245);
        private static readonly Color Surface = new Color(14, 32, 48, 255);
        private static readonly Color SurfaceHover = new Color(22, 48, 70, 255);
        private static readonly Color Border = new Color(61, 132, 163, 255);
        private static readonly Color Accent = new Color(57, 208, 240, 255);
        private static readonly Color TextColor = new Color(232, 242, 248, 255);
        private static readonly Color Muted = new Color(143, 168, 184, 255);
        private static readonly Color Good = new Color(57, 224, 122, 255);
        private static readonly Color Warn = new Color(240, 194, 71, 255);
        private static readonly Color Bad = new Color(240, 96, 90, 255);

        private static readonly string[] Pages = { "My grids", "Block limits", "Kits", "Games", "Teleport", "Faction", "Server rules", "Backups", "Admin", "Welcome", "Commands" };
        private const int PageGrids = 0;
        private const int PageLimits = 1;
        private const int PageKits = 2;
        private const int PageGames = 3;
        private const int PageTeleport = 4;
        private const int PageFaction = 5;
        private const int PageRules = 6;
        private const int PageBackups = 7;
        private const int PageAdmin = 8;
        /// <summary>0.2.0: the owner's message of the day and rules; first in the sidebar.</summary>
        private const int PageWelcome = 9;
        /// <summary>L7-13: the panel's !help, for every rank: what this rank may use (staff.caps).</summary>
        private const int PageCommands = 10;
        /// <summary>The sidebar's order (and Tab's): Welcome first, then the rest as before.</summary>
        private static readonly int[] SidebarOrder = { PageWelcome, PageGrids, PageLimits, PageKits, PageGames, PageTeleport, PageFaction, PageRules, PageBackups, PageCommands, PageAdmin };

        private const float Left = 0.08f;
        private const float Top = 0.09f;
        private const float Width = 0.84f;
        private const float Height = 0.82f;
        private const float SidebarWidth = 0.16f;
        private const float RowHeight = 0.036f;
        private const float CompactRow = 0.029f;
        private const int VisibleRows = 11;

        private readonly HeimdallPanelSession _session;
        private readonly List<Button> _buttons = new List<Button>();
        private MyStringId _square;
        private string _font = "White";
        private int _page;
        private PanelResponse _grids;
        private PanelResponse _profile;
        private PanelResponse _limits;
        private PanelResponse _spawn;
        private PanelResponse _faction;
        private PanelResponse _rules;
        private PanelResponse _backups;
        private PanelResponse _kits;
        private PanelResponse _games;
        /// <summary>The Games page shows only when the server says games=1 (HEIMDALL_PANEL_GAMES, off by default).</summary>
        private bool _gamesOpen;
        private PanelResponse _adminPlayers;
        private PanelResponse _welcome;
        private DateTime _welcomeRefreshUtc = DateTime.MaxValue;
        /// <summary>The server offers the tour (first join, never finished, skipped or declined): the Welcome page asks.</summary>
        private bool _tourOffer;
        /// <summary>The tour now running was the server's offer (its end is recorded); false for a replay from the Tutorial button.</summary>
        private bool _tourOffered;
        /// <summary>The tour's step, or -1 when no tour is running.</summary>
        private int _tourStep = -1;
        private readonly List<TourStep> _tour = new List<TourStep>();
        /// <summary>While the tour card is up: page texts and buttons below this line are not drawn (the card covers them).</summary>
        private float _coverTop = 2f;
        private bool _drawingCover;
        /// <summary>L7-08: why a page's own answer was refused ("Kits are not running on this server."), shown in the page.</summary>
        private readonly Dictionary<string, string> _pageErrors = new Dictionary<string, string>();
        private PanelResponse _adminGrids;
        /// <summary>Staff see the Admin page: the server's rank on its answers says so (cosmetic; Commands decides).</summary>
        private bool _staff;
        /// <summary>L7-07b: off, cluster, node or zone:id where the player stands, from the server's last answer (empty: unknown).</summary>
        private string _pve = string.Empty;
        private DateTime _kitsAtUtc;
        private DateTime _kitsRefreshUtc = DateTime.MaxValue;
        private readonly Dictionary<string, List<Run>> _icons = new Dictionary<string, List<Run>>();
        private readonly HashSet<string> _noIcon = new HashSet<string>();
        private readonly Dictionary<string, bool> _sprites = new Dictionary<string, bool>();
        private float _aspect = 16f / 9f;
        private string _motd;
        private string _status = "Loading your grids...";
        private Color _statusColor = Muted;
        private int _scroll;
        private int _scrollRows;
        private int _scrollVisible = VisibleRows;
        private Button _confirm;
        private string _confirmText;

        private sealed class Button
        {
            public Vector2 Min;
            public Vector2 Max;
            public string Op;
            public string Arg;
            public string Arg2;
            public string Name;
            public long Price;
        }

        private sealed class TourStep
        {
            public int Page;
            public string Title;
            public string Text;
        }

        /// <summary>A horizontal run of one colour in a kit picture (24 x 24 cells).</summary>
        private struct Run
        {
            public int X;
            public int Y;
            public int Length;
            public Color Color;
        }

        public HeimdallPanelScreen(HeimdallPanelSession session)
            : base("HeimdallPanel", new Vector2(0.5f, 0.5f), new Vector2(Width, Height), new Vector4(0f, 0f, 0f, 0f), null, false)
        {
            _session = session;
            CloseOnEscape = true;
            CloseButtonEnabled = false;
            DrawMouseCursor = true;
            EnabledBackgroundFade = true;
        }

        protected override void OnOpened()
        {
            _square = MyStringId.GetOrCompute("Square");
            if (!MyScreenSpaceSprite.IsMaterialAvailable(_square))
            {
                _square = MyStringId.GetOrCompute("WhiteDot");
            }

            if (!MyScreenSpaceText.IsFontAvailable(_font))
            {
                _font = "Debug";
            }

            // Normalized x and y differ in length: a square picture needs the screen's aspect.
            var pixels = MyScreenSpace.NormalizedSizeToPixels(new Vector2(1f, 1f));
            if (pixels.X > 0 && pixels.Y > 0)
            {
                _aspect = pixels.X / pixels.Y;
            }
        }

        /// <summary>A server answer (or a client timeout) for one of our requests.</summary>
        public void Deliver(PanelResponse response)
        {
            var ok = response.Status == HeimdallPanelMessage.StatusOk;
            var rank = Meta(response, "rank");
            if (rank == "moderator" || rank == "admin" || rank == "owner" || ok && response.Op.StartsWith("admin.", StringComparison.Ordinal))
            {
                _staff = true;
            }
            else if (rank == "player" && !_caps.Staff)
            {
                _staff = false;
            }

            var pve = Meta(response, "pve");
            if (pve.Length > 0)
            {
                _pve = pve;
            }

            if (DeliverStaff(response) || DeliverGame(response))
            {
                return;
            }

            if (response.Op == HeimdallPanelMessage.OpGrids && ok || response.Op == HeimdallPanelMessage.OpGames)
            {
                // The grids answer carries the server's switch; a games answer says so itself.
                _gamesOpen = response.Op == HeimdallPanelMessage.OpGrids ? Meta(response, "games") == "1" : ok || Meta(response, "reason") != "games-off";
            }
            if (ok && Store(response))
            {
                return;
            }

            if (response.Op == HeimdallPanelMessage.OpKitIcon)
            {
                var iconMeta = HeimdallPanelMessage.ParseMeta(response.Meta);
                string kit, revision;
                iconMeta.TryGetValue("kit", out kit);
                iconMeta.TryGetValue("revision", out revision);
                var key = (kit ?? string.Empty) + ":" + (revision ?? string.Empty);
                if (ok)
                {
                    _icons[key] = Runs(response);
                }
                else
                {
                    _noIcon.Add(key);
                }

                return;
            }

            if (response.Op == HeimdallPanelMessage.OpKitClaim)
            {
                // Whatever happened, the tiles changed or may have: read them again shortly.
                _kitsRefreshUtc = DateTime.UtcNow.AddSeconds(2.5);
                SetStatus(response.Text.Length > 0 ? response.Text : ok ? "Claimed." : "Not claimed. " + Plain(response.Status), ok ? Good : Warn);
                return;
            }

            if (response.Op == HeimdallPanelMessage.OpMotd)
            {
                // No message of the day, or this rank may not read it: the page still shows the settings.
                _motd = string.Empty;
                return;
            }

            if (ok)
            {
                SetStatus(response.Text, Good);
                if (response.Op == HeimdallPanelMessage.OpFix || response.Op == HeimdallPanelMessage.OpKeep)
                {
                    // A fixed ship has new IDs and a kept one has lost its respawn mark: list again.
                    _session.Send(HeimdallPanelMessage.OpGrids, new string[0]);
                }
                else if (response.Op == HeimdallPanelMessage.OpSpawn)
                {
                    _session.Send(HeimdallPanelMessage.OpSpawnInfo, new string[0]);
                }

                return;
            }

            var meta = HeimdallPanelMessage.ParseMeta(response.Meta);
            string seconds;
            if (response.Status == "cooldown" && meta.TryGetValue("cooldownSeconds", out seconds) && seconds.Length > 0)
            {
                SetStatus("On cooldown: try again in " + seconds + " s.", Warn);
                return;
            }

            // L9-14 #6: a refusal the staff words cover (target-outranks: the player's rank is equal or above).
            string reasonCode;
            meta.TryGetValue("reason", out reasonCode);
            // Commands' old-path denial is chat text ("Denied: !panel playergrids (target-outranks, rank moderator).");
            // a refusal the panel has its own words for reads in those.
            var words = StaffView.Refusal(reasonCode, null);
            var why = words != null && (response.Text.Length == 0 || response.Text.StartsWith("Denied:", StringComparison.Ordinal)) ? words
                : response.Text.Length > 0 ? response.Text : Plain(response.Status);
            if (IsLoadOp(response.Op) && response.Status != "cooldown" && response.Status != "busy")
            {
                // The page has nothing to show: say why in the page itself, not only in the status line.
                _pageErrors[response.Op] = why;
            }

            SetStatus(why, response.Status == "denied" ? Bad : Warn);
        }

        private static bool IsLoadOp(string op)
        {
            for (var page = 0; page < Pages.Length; page++)
            {
                if (LoadOp(page) == op)
                {
                    return true;
                }
            }

            return false;
        }

        /// <summary>A failed answer with no text of its own, in plain words (never the status code).</summary>
        private static string Plain(string status)
        {
            switch (status)
            {
                case "denied": return "Your rank cannot do that on this server.";
                case "refused": return "The server does not allow that from the panel.";
                case "timeout": return "No answer from the server. Try again in a moment.";
                case "busy": return "The server is busy with your last request. Try again in a moment.";
                case "cooldown": return "That is on cooldown. Try again in a moment.";
                default: return "That did not work. Try again, or ask an admin.";
            }
        }

        /// <summary>An ok answer that fills a page. False for an action's answer.</summary>
        private bool Store(PanelResponse response)
        {
            _pageErrors.Remove(response.Op);
            var text = response.Text.Length > 0 ? response.Text : "Updated.";
            switch (response.Op)
            {
                case HeimdallPanelMessage.OpGrids:
                    _grids = response;
                    break;
                case HeimdallPanelMessage.OpProfile:
                    _profile = response;
                    break;
                case HeimdallPanelMessage.OpLimits:
                    _limits = response;
                    break;
                case HeimdallPanelMessage.OpSpawnInfo:
                    _spawn = response;
                    break;
                case HeimdallPanelMessage.OpFaction:
                    _faction = response;
                    break;
                case HeimdallPanelMessage.OpRules:
                    _rules = response;
                    // The owner's own words come from the message of the day.
                    _session.Send(HeimdallPanelMessage.OpMotd, new string[0]);
                    break;
                case HeimdallPanelMessage.OpMotd:
                    _motd = response.Text;
                    return true;
                case HeimdallPanelMessage.OpBackups:
                    _backups = response;
                    break;
                case HeimdallPanelMessage.OpAdminPlayers:
                    _adminPlayers = response;
                    _adminGrids = null;
                    break;
                case HeimdallPanelMessage.OpAdminGrids:
                    _adminGrids = response;
                    break;
                case HeimdallPanelMessage.OpAdminInspect:
                    _profile = response;
                    break;
                case HeimdallPanelMessage.OpGames:
                    _games = response;
                    // L8's wallet cache is still fetching: ask again in a few seconds.
                    _gamesRefreshUtc = Meta(response, "state") == "loading" ? DateTime.UtcNow.AddSeconds(3) : DateTime.MaxValue;
                    break;
                case HeimdallPanelMessage.OpWelcome:
                    _welcome = response;
                    // L5's node is still reading this player's flags: ask again in a few seconds.
                    _welcomeRefreshUtc = Meta(response, "state") == "loading" ? DateTime.UtcNow.AddSeconds(3) : DateTime.MaxValue;
                    if (Meta(response, "tour") == "offer" && _tourStep < 0)
                    {
                        _tourOffer = true;
                    }

                    if (_page == PageWelcome)
                    {
                        _scroll = 0;
                    }

                    // The page shows the owner's words; the status line only says when there are none.
                    SetStatus(response.Text, Muted);
                    return true;
                case HeimdallPanelMessage.OpKits:
                    _kits = response;
                    _kitsAtUtc = DateTime.UtcNow;
                    // L5's node is still syncing this player: ask again in a few seconds.
                    _kitsRefreshUtc = Meta(response, "kitsState") == "loading" ? DateTime.UtcNow.AddSeconds(3) : DateTime.MaxValue;
                    break;
                default:
                    return false;
            }

            if (response.Op != HeimdallPanelMessage.OpProfile && response.Op != HeimdallPanelMessage.OpAdminInspect)
            {
                _scroll = 0;
            }

            SetStatus(text, Muted);
            return true;
        }

        private void SetStatus(string text, Color color)
        {
            _status = text ?? string.Empty;
            _statusColor = color;
        }

        // ---- input ------------------------------------------------------

        protected override void OnHandleInput()
        {
            var input = MyAPIGateway.Input;
            if (input == null)
            {
                return;
            }

            var wheel = input.DeltaMouseScrollWheelValue();
            if (wheel != 0)
            {
                ScrollBy(wheel > 0 ? -1 : 1);
            }

            // L7-13: a staff form's typed field takes the keyboard.
            if (StaffInput(input) || GameInput(input))
            {
                // Typing takes the keys, not the mouse: a click still reaches the buttons.
                ClickUnderCursor(input);
                return;
            }

            // 0.2.0: with the tour card up, Enter is its main button and Tab / Shift+Tab move through the tour.
            if (CardVisible && input.IsNewKeyPressed(MyKeys.Enter))
            {
                Click(new Button { Op = _tourStep >= 0 ? "tour-next" : "tour-start" });
                return;
            }

            if (_tourStep >= 0 && input.IsNewKeyPressed(MyKeys.Tab))
            {
                Click(new Button { Op = input.IsAnyShiftKeyPressed() ? "tour-back" : "tour-next" });
                return;
            }

            // L7-07: the keyboard. Esc is OnCancelling (the game's own close key).
            if (_confirm != null && input.IsNewKeyPressed(MyKeys.Enter))
            {
                Click(new Button { Op = "confirm" });
                return;
            }

            if (input.IsNewKeyPressed(MyKeys.Tab))
            {
                NextPage(input.IsAnyShiftKeyPressed() ? -1 : 1);
                return;
            }

            if (input.IsNewKeyPressed(MyKeys.Down))
            {
                ScrollBy(1);
            }
            else if (input.IsNewKeyPressed(MyKeys.Up))
            {
                ScrollBy(-1);
            }
            else if (input.IsNewKeyPressed(MyKeys.PageDown))
            {
                ScrollBy(Math.Max(1, _scrollVisible - 1));
            }
            else if (input.IsNewKeyPressed(MyKeys.PageUp))
            {
                ScrollBy(-Math.Max(1, _scrollVisible - 1));
            }

            ClickUnderCursor(input);
        }

        private void ClickUnderCursor(VRage.ModAPI.IMyInput input)
        {
            if (!input.IsNewLeftMousePressed())
            {
                return;
            }

            Vector2 cursor;
            if (!MyScreenSpace.TryGetCursorPosition(out cursor))
            {
                return;
            }

            foreach (var button in _buttons)
            {
                if (cursor.X >= button.Min.X && cursor.X <= button.Max.X && cursor.Y >= button.Min.Y && cursor.Y <= button.Max.Y)
                {
                    Click(button);
                    return;
                }
            }
        }

        /// <summary>Esc: a question is cancelled first (the panel stays open); with none, the panel closes.</summary>
        protected override bool OnCancelling()
        {
            if (_tourStep >= 0)
            {
                // Esc ends a running tour like Skip; the panel stays open.
                EndTour("skip");
                return false;
            }

            if (StaffCancel() || GameCancel())
            {
                return false;
            }

            if (_confirm != null)
            {
                _confirm = null;
                SetStatus("Nothing was changed.", Muted);
                return false;
            }

            return true;
        }

        private void ScrollBy(int rows)
        {
            if (_scrollRows > _scrollVisible)
            {
                _scroll = Math.Max(0, Math.Min(_scrollRows - _scrollVisible, _scroll + rows));
            }
        }

        private bool Visible(int page)
        {
            // L7-13: Commands hides only on a server whose Commands has no staff slots yet.
            return !(page == PageAdmin && !_staff || page == PageGames && !_gamesOpen
                || page == PageCommands && _capsResponse != null && Meta(_capsResponse, "reason") == "no-staff-slot");
        }

        /// <summary>Tab / Shift+Tab: the next or previous page the sidebar shows.</summary>
        private void NextPage(int step)
        {
            var at = Math.Max(0, Array.IndexOf(SidebarOrder, _page));
            for (var i = 0; i < SidebarOrder.Length; i++)
            {
                at = (at + step + SidebarOrder.Length) % SidebarOrder.Length;
                if (Visible(SidebarOrder[at]))
                {
                    ShowPage(SidebarOrder[at]);
                    return;
                }
            }
        }

        private void Click(Button button)
        {
            if (button.Op == "close")
            {
                Close();
                return;
            }

            if (TourClick(button.Op))
            {
                return;
            }

            if (button.Op == "page")
            {
                ShowPage(int.Parse(button.Arg));
                return;
            }

            if (button.Op == "back")
            {
                if (_profile != null)
                {
                    _profile = null;
                }
                else
                {
                    _adminGrids = null;
                }

                _scroll = 0;
                return;
            }

            if (button.Op == "cancel")
            {
                _confirm = null;
                SetStatus("Nothing was changed.", Muted);
                return;
            }

            var question = Question(button);
            if (question != null)
            {
                // These change something: ask first, in the panel.
                _confirm = button;
                _confirmText = question;
                return;
            }

            if (button.Op == "confirm" && _confirm != null)
            {
                button = _confirm;
                _confirm = null;
            }

            if (StaffClick(button) || GameClick(button))
            {
                return;
            }

            var args = button.Arg2 != null ? new[] { button.Arg, button.Arg2 } : button.Arg != null ? new[] { button.Arg } : new string[0];
            if (!_session.Send(button.Op, args))
            {
                SetStatus("Still waiting for the server...", Muted);
                return;
            }

            SetStatus(Working(button.Op), Muted);
        }

        private string Question(Button button)
        {
            switch (button.Op)
            {
                case HeimdallPanelMessage.OpFix:
                    return "Fix " + Clip(button.Name, 28) + "? It is backed up, then reloaded where it is. Nobody may be in it.";
                case HeimdallPanelMessage.OpKeep:
                    return "Keep " + Clip(button.Name, 28) + "? It will no longer be removed as a respawn ship.";
                case HeimdallPanelMessage.OpSpawn:
                    return "Teleport to the spawn point? Your ships stay where they are.";
                case HeimdallPanelMessage.OpRestore:
                    return "Restore " + Clip(button.Name, 28) + "? It appears near you. Each backup can be restored once.";
                case HeimdallPanelMessage.OpKitClaim:
                    return button.Price > 0 ? PaidQuestion(button) : null;
                case HeimdallPanelMessage.OpAdminGoto:
                    return "Teleport yourself to " + Clip(button.Name, 28) + "? It is recorded in the audit log.";
                default:
                    return null;
            }
        }

        private static string Working(string op)
        {
            switch (op)
            {
                case HeimdallPanelMessage.OpProfile: return "Reading grid info...";
                case HeimdallPanelMessage.OpPing: return "Placing a marker...";
                case HeimdallPanelMessage.OpFix: return "Backing up, then fixing the ship (this can take a minute)...";
                case HeimdallPanelMessage.OpKeep: return "Keeping the ship...";
                case HeimdallPanelMessage.OpSpawn: return "Teleporting...";
                case HeimdallPanelMessage.OpRestore: return "Asking for the restore...";
                case HeimdallPanelMessage.OpKitClaim: return "Claiming...";
                case HeimdallPanelMessage.OpAdminGoto: return "Teleporting...";
                case HeimdallPanelMessage.OpAdminInspect: return "Reading grid info...";
                default: return "Loading...";
            }
        }

        /// <summary>Open a sidebar page; the first visit asks the server for it.</summary>
        private void ShowPage(int page)
        {
            if (page == _page && _profile == null)
            {
                return;
            }

            _page = page;
            _profile = null;
            CloseForm();
            _toolsSteam = null;
            CloseGame();
            _confirm = null;
            _scroll = 0;
            var op = LoadOp(page);
            if (op != null && Loaded(page) == null)
            {
                _session.Send(op, new string[0]);
                SetStatus("Loading " + Pages[page].ToLowerInvariant() + "...", Muted);
            }
            else
            {
                SetStatus(string.Empty, Muted);
            }
        }

        private static string LoadOp(int page)
        {
            switch (page)
            {
                case PageGrids: return HeimdallPanelMessage.OpGrids;
                case PageLimits: return HeimdallPanelMessage.OpLimits;
                case PageTeleport: return HeimdallPanelMessage.OpSpawnInfo;
                case PageFaction: return HeimdallPanelMessage.OpFaction;
                case PageRules: return HeimdallPanelMessage.OpRules;
                case PageBackups: return HeimdallPanelMessage.OpBackups;
                case PageKits: return HeimdallPanelMessage.OpKits;
                case PageGames: return HeimdallPanelMessage.OpGames;
                case PageAdmin: return HeimdallPanelMessage.OpAdminPlayers;
                case PageWelcome: return HeimdallPanelMessage.OpWelcome;
                case PageCommands: return HeimdallPanelMessage.OpStaffCaps;
                default: return null;
            }
        }

        private PanelResponse Loaded(int page)
        {
            switch (page)
            {
                case PageGrids: return _grids;
                case PageLimits: return _limits;
                case PageTeleport: return _spawn;
                case PageFaction: return _faction;
                case PageRules: return _rules;
                case PageBackups: return _backups;
                case PageKits: return _kits;
                case PageGames: return _games;
                case PageAdmin: return _adminPlayers;
                case PageWelcome: return _welcome;
                case PageCommands: return _capsResponse;
                default: return null;
            }
        }

        // ---- drawing ----------------------------------------------------

        protected override void OnDraw(float transitionAlpha)
        {
            _buttons.Clear();
            RefreshCaps();
            _scrollRows = 0;
            _scrollVisible = VisibleRows;
            _coverTop = CardVisible ? Top + Height - CardHeight : 2f;
            Rect(Left, Top, Width, Height, Back);
            Outline(Left, Top, Width, Height, Border);

            // Header.
            Label("HEIMDALL", Left + 0.015f, Top + 0.015f, 0.9f, Accent);
            Label(_session.Preview ? "Player panel  -  PREVIEW (offline world, sample data)" : "Player panel", Left + 0.11f, Top + 0.018f, 0.75f, _session.Preview ? Warn : Muted);
            AddButton("Close", Left + Width - 0.075f, Top + 0.012f, 0.06f, 0.03f, "close", null, false);
            DrawPveBadge(Left + Width - 0.085f, Top + 0.012f);
            Rect(Left, Top + 0.055f, Width, 0.0015f, Border);

            // Sidebar.
            var y = Top + 0.075f;
            foreach (var i in SidebarOrder)
            {
                if (!Visible(i))
                {
                    continue;
                }

                var active = i == _page;
                if (active)
                {
                    Rect(Left + 0.008f, y - 0.004f, SidebarWidth - 0.016f, 0.034f, SurfaceHover);
                    Rect(Left + 0.008f, y - 0.004f, 0.003f, 0.034f, Accent);
                }
                else if (_tourStep < 0)
                {
                    // During the tour the card moves between pages; the sidebar only shows where it is.
                    _buttons.Add(new Button { Min = new Vector2(Left + 0.008f, y - 0.004f), Max = new Vector2(Left + SidebarWidth - 0.008f, y + 0.03f), Op = "page", Arg = i.ToString() });
                }

                Label(Pages[i], Left + 0.02f, y, 0.72f, active ? TextColor : Muted);

                y += 0.042f;
            }

            // 0.2.0: the tour, any time (a replay records nothing on the server).
            AddButton(_tourStep >= 0 ? "Tour running" : "Tutorial", Left + 0.012f, Top + Height - 0.112f, SidebarWidth - 0.024f, 0.032f, _tourStep >= 0 ? "none" : "tutorial", null, false);
            Label(_tourStep >= 0 ? "Tab: next step" : "Tab: next page", Left + 0.02f, Top + Height - 0.062f, 0.6f, Muted, false, SidebarWidth - 0.03f);
            Label(_tourStep >= 0 ? "Esc: end tour" : "Esc: close", Left + 0.02f, Top + Height - 0.035f, 0.6f, Muted, false, SidebarWidth - 0.03f);
            Rect(Left + SidebarWidth, Top + 0.057f, 0.0015f, Height - 0.057f, Border);

            var x = Left + SidebarWidth + 0.02f;
            var contentWidth = Width - SidebarWidth - 0.04f;
            var contentTop = Top + 0.075f;
            switch (_page)
            {
                case PageLimits:
                    DrawLimits(x, contentTop, contentWidth);
                    break;
                case PageTeleport:
                    DrawTeleport(x, contentTop, contentWidth);
                    break;
                case PageFaction:
                    DrawFaction(x, contentTop, contentWidth);
                    break;
                case PageRules:
                    DrawRules(x, contentTop, contentWidth);
                    break;
                case PageBackups:
                    DrawBackups(x, contentTop, contentWidth);
                    break;
                case PageKits:
                    DrawKits(x, contentTop, contentWidth);
                    break;
                case PageGames:
                    DrawGames(x, contentTop, contentWidth);
                    break;
                case PageWelcome:
                    DrawWelcome(x, contentTop, contentWidth);
                    break;
                case PageCommands:
                    DrawCommands(x, contentTop, contentWidth);
                    break;
                case PageAdmin:
                    if (_form != null)
                    {
                        DrawStaffForm(x, contentTop, contentWidth);
                    }
                    else if (_profile != null)
                    {
                        DrawProfile(x, contentTop, contentWidth);
                    }
                    else if (_toolsSteam != null)
                    {
                        DrawStaffTools(x, contentTop, contentWidth);
                    }
                    else if (_adminGrids != null)
                    {
                        DrawAdminGrids(x, contentTop, contentWidth);
                    }
                    else
                    {
                        DrawAdminPlayers(x, contentTop, contentWidth);
                    }

                    break;
                default:
                    if (_profile != null)
                    {
                        DrawProfile(x, contentTop, contentWidth);
                    }
                    else
                    {
                        DrawGrids(x, contentTop, contentWidth);
                    }

                    break;
            }

            // L7-08: a page whose own answer was refused (the feature is off or not running here) says so in its body.
            var loadOp = LoadOp(_page);
            string pageError;
            if (loadOp != null && Loaded(_page) == null && _profile == null && _pageErrors.TryGetValue(loadOp, out pageError))
            {
                var bodyY = contentTop + (_page == PageRules || _page == PageBackups || _page == PageAdmin || _page == PageWelcome || _page == PageCommands ? 0.06f : 0.15f);
                foreach (var line in HeimdallPanelText.Wrap(pageError, 0.7f, contentWidth, 3))
                {
                    Label(line, x, bodyY, 0.7f, Muted, false, contentWidth);
                    bodyY += 0.026f;
                }
            }

            if (CardVisible)
            {
                // The tour card takes the status line's place (and the rows above it).
                DrawTourCard(x, contentWidth);
                return;
            }

            // Status line.
            Rect(Left + SidebarWidth, Top + Height - 0.045f, Width - SidebarWidth, 0.0015f, Border);
            if (_confirm != null)
            {
                Rect(Left + SidebarWidth + 0.0015f, Top + Height - 0.0435f, Width - SidebarWidth - 0.003f, 0.042f, SurfaceHover);
                Label(_confirmText, x, Top + Height - 0.035f, 0.62f, Warn, false, Left + Width - 0.175f - x);
                AddButton("Cancel", Left + Width - 0.085f, Top + Height - 0.039f, 0.07f, 0.032f, "cancel", null, false);
                AddButton("Confirm", Left + Width - 0.165f, Top + Height - 0.039f, 0.075f, 0.032f, "confirm", null, true);
            }
            else
            {
                var statusRoom = Left + Width - 0.006f - x;
                if (HeimdallPanelText.Width(_status, 0.66f) <= statusRoom)
                {
                    Label(_status, x, Top + Height - 0.035f, 0.66f, _statusColor);
                }
                else
                {
                    // A long answer (a refusal naming a 34-character backup id, say) gets two
                    // smaller lines rather than losing its end to "...".
                    var lineY = Top + Height - 0.042f;
                    foreach (var line in HeimdallPanelText.Wrap(_status, MinScale, statusRoom, 2))
                    {
                        Label(line, x, lineY, MinScale, _statusColor);
                        lineY += MinScale * HeimdallPanelText.LineHeight + 0.002f;
                    }
                }
            }
        }

        /// <summary>The page title and its Refresh button.</summary>
        private void Heading(string title, float x, float y, float width, string op)
        {
            Label(title, x, y, 0.8f, TextColor);
            if (op != null)
            {
                AddButton(_session.Waiting(op) ? "..." : "Refresh", x + width - 0.08f, y - 0.004f, 0.08f, 0.03f, op, null, false);
            }
        }

        private void DrawGrids(float x, float y, float width)
        {
            var meta = HeimdallPanelMessage.ParseMeta(_grids != null ? _grids.Meta : null);
            var cardWidth = (width - 0.03f) / 3f;
            Card(x, y, cardWidth, "Grids", Value(meta, "grids"));
            Card(x + cardWidth + 0.015f, y, cardWidth, "Blocks used", Value(meta, "blocks"));
            var limit = Value(meta, "pcuLimit");
            Card(x + 2 * (cardWidth + 0.015f), y, cardWidth, "PCU", Value(meta, "pcu") + (limit == "-" || limit == "-1" ? string.Empty : " / " + limit));
            y += 0.1f;

            var pveLine = PveLine(_pve);
            if (pveLine.Length > 0)
            {
                Label(pveLine, x, y - 0.012f, 0.6f, Good, false, width);
                y += 0.014f;
            }

            Heading("My grids", x, y, width, HeimdallPanelMessage.OpGrids);
            y += 0.04f;

            // L7-02a: the server says whether Fix ship is on (an older server without the key had it on).
            string fixFlag;
            var fixOn = !meta.TryGetValue("fix", out fixFlag) || fixFlag == "1";
            var nameX = x;
            var blocksX = x + width * 0.30f;
            var distanceX = x + width * 0.38f;
            var statusX = x + width * 0.47f;
            var buttonsX = x + width - 0.225f;
            Label("NAME", nameX, y, 0.55f, Muted);
            Label("BLOCKS", blocksX, y, 0.55f, Muted);
            Label("DISTANCE", distanceX, y, 0.55f, Muted);
            Label("STATUS", statusX, y, 0.55f, Muted);
            y += 0.026f;

            if (_grids == null)
            {
                return;
            }

            if (_grids.Rows == 0)
            {
                Label("You own no grids on this server.", x, y + 0.01f, 0.7f, Muted);
                return;
            }

            _scrollRows = _grids.Rows;
            for (var row = _scroll; row < _grids.Rows && row < _scroll + VisibleRows; row++)
            {
                Rect(x, y, width, RowHeight - 0.004f, (row & 1) == 0 ? Surface : Back);
                var id = _grids.Cell(row, 0);
                var name = _grids.Cell(row, 1);
                Label(name, nameX + 0.006f, y + 0.007f, 0.66f, TextColor, false, blocksX - nameX - 0.012f);
                Label(_grids.Cell(row, 2), blocksX, y + 0.007f, 0.66f, TextColor, false, distanceX - blocksX - 0.006f);
                var distance = _grids.Cell(row, 4);
                Label(distance == "-1" ? "-" : Distance(distance), distanceX, y + 0.007f, 0.66f, TextColor, false, statusX - distanceX - 0.006f);
                DrawStatus(_grids, row, statusX, y + 0.007f, buttonsX - 0.006f);
                AddButton("Ping", buttonsX, y + 0.003f, 0.05f, RowHeight - 0.01f, HeimdallPanelMessage.OpPing, id, false);
                AddButton("Info", buttonsX + 0.056f, y + 0.003f, 0.065f, RowHeight - 0.01f, HeimdallPanelMessage.OpProfile, id, false);
                if (fixOn)
                {
                    AddButton("Fix", buttonsX + 0.127f, y + 0.003f, 0.042f, RowHeight - 0.01f, HeimdallPanelMessage.OpFix, id, false).Name = name;
                }

                if (_grids.Cell(row, 9) == "1")
                {
                    AddButton("Keep", buttonsX + 0.175f, y + 0.003f, 0.05f, RowHeight - 0.01f, HeimdallPanelMessage.OpKeep, id, true).Name = name;
                }
                y += RowHeight;
            }

            MoreRows(_grids.Rows, VisibleRows, x, y);
        }

        /// <summary>The status words, measured, up to <paramref name="right"/>: cleanup and respawn first (they need action), then power, then beacon.</summary>
        private void DrawStatus(PanelResponse grids, int row, float x, float y, float right)
        {
            var powered = grids.Cell(row, 5);
            var beacons = grids.Cell(row, 6);
            var cleanup = grids.Cell(row, 8);
            var words = new List<KeyValuePair<string, Color>>();
            if (cleanup.Length > 0 && cleanup != "-1")
            {
                words.Add(new KeyValuePair<string, Color>("Cleanup " + cleanup + " d", Bad));
            }

            if (grids.Cell(row, 9) == "1")
            {
                words.Add(new KeyValuePair<string, Color>("Respawn", Warn));
            }

            // L7-15: a concealed grid is paused far from players (L4); its power is as of conceal time, so it is not shown.
            if (grids.Cell(row, 10) == "1")
            {
                words.Add(new KeyValuePair<string, Color>("Concealed", Muted));
            }
            else
            {
                words.Add(new KeyValuePair<string, Color>(powered == "1" ? "Powered" : powered == "0" ? "No power" : "Power ?", powered == "1" ? Good : Warn));
            }
            if (beacons != "0" && beacons.Length > 0)
            {
                words.Add(new KeyValuePair<string, Color>("Beacon", Accent));
            }

            var at = x;
            foreach (var word in words)
            {
                var w = HeimdallPanelText.Width(word.Key, 0.6f);
                if (at + w > right)
                {
                    break;
                }

                Label(word.Key, at, y, 0.6f, word.Value);
                at += w + 0.01f;
            }
        }

        /// <summary>L4's words for a concealed grid (CONCEALMENT.md 5.2).</summary>
        public const string ConcealedText = "Concealed (paused, far from players)";

        private void DrawProfile(float x, float y, float width)
        {
            var meta = HeimdallPanelMessage.ParseMeta(_profile.Meta);
            AddButton("< Back", x, y - 0.004f, 0.08f, 0.03f, "back", null, false);
            // L7-14 (L4's audit): "Grid info", only what the server knows. No update-rate estimate (a timed profiler comes after 0.2.0).
            Label("Grid info: " + Value(meta, "name"), x + 0.1f, y, 0.8f, TextColor, false, width - 0.1f);
            y += 0.045f;
            var cardWidth = (width - 0.045f) / 4f;
            Card(x, y, cardWidth, "Blocks", Value(meta, "blocks"));
            Card(x + (cardWidth + 0.015f), y, cardWidth, "PCU", Value(meta, "pcu"));
            var size = Value(meta, "size");
            int attached;
            Card(x + 2 * (cardWidth + 0.015f), y, cardWidth, int.TryParse(Value(meta, "grids"), out attached) && attached > 1 ? "Size (+ attached)" : "Size", (size == "large" ? "Large" : size == "small" ? "Small" : "-") + (attached > 1 ? " +" + (attached - 1) : string.Empty));
            var physics = Value(meta, "physics");
            // L7-15: a concealed grid shows L4's words instead of speed and power (Grid info and Inspect never reveal it).
            var concealed = Value(meta, "concealed") == "1";
            Card(x + 3 * (cardWidth + 0.015f), y, cardWidth, "Moving", concealed ? "Paused" : physics == "static" ? "Static" : physics == "asleep" ? "At rest" : Value(meta, "speed") + " m/s");
            y += 0.1f;
            if (concealed)
            {
                Label(ConcealedText, x, y, 0.62f, Warn, false, width);
                y += 0.03f;
            }

            var powered = Value(meta, "powered");
            var facts = new[]
            {
                "Owner: " + Value(meta, "owner"),
                "Power: " + (concealed ? "paused" : powered == "1" ? "on" : powered == "0" ? "off" : "unknown"),
                "From you: " + (Value(meta, "distanceM") == "-1" ? "-" : Distance(Value(meta, "distanceM"))),
                "Server: " + Value(meta, "server")
            };
            var factWidth = width / 4f;
            for (var i = 0; i < facts.Length; i++)
            {
                Label(facts[i], x + i * factWidth, y, 0.62f, TextColor, false, factWidth - 0.008f);
            }

            y += 0.036f;
            Label("BLOCK TYPE", x, y, 0.55f, Muted);
            Label("COUNT", x + width * 0.4f, y, 0.55f, Muted);
            Label("PCU", x + width * 0.52f, y, 0.55f, Muted);
            Label("SHARE OF PCU", x + width * 0.64f, y, 0.55f, Muted);
            y += 0.026f;
            for (var row = 0; row < _profile.Rows && row < (concealed ? 10 : 11); row++)
            {
                Rect(x, y, width, RowHeight - 0.006f, (row & 1) == 0 ? Surface : Back);
                Label(_profile.Cell(row, 0), x + 0.006f, y + 0.006f, 0.62f, TextColor, false, width * 0.4f - 0.012f);
                Label(_profile.Cell(row, 1), x + width * 0.4f, y + 0.006f, 0.62f, TextColor);
                Label(_profile.Cell(row, 2), x + width * 0.52f, y + 0.006f, 0.62f, TextColor);
                int share;
                int.TryParse(_profile.Cell(row, 4), out share);
                Bar(x + width * 0.64f, y, width * 0.32f, share);
                y += RowHeight - 0.002f;
            }

            Label("Counts and PCU of this grid" + (Value(meta, "grids") != "1" ? " and the grids attached to it" : string.Empty) + ". Cooldown " + Value(meta, "cooldownSeconds") + " s.", x, y + 0.008f, 0.55f, Muted);
        }

        // ---- Block limits -------------------------------------------------

        private void DrawLimits(float x, float y, float width)
        {
            var meta = HeimdallPanelMessage.ParseMeta(_limits != null ? _limits.Meta : null);
            var cardWidth = (width - 0.03f) / 3f;
            var pcuMax = Value(meta, "pcuMax");
            var blocksMax = Value(meta, "blocksMax");
            Card(x, y, cardWidth, "PCU used", Value(meta, "pcu") + (pcuMax == "-" || pcuMax == "-1" ? string.Empty : " / " + pcuMax));
            Card(x + cardWidth + 0.015f, y, cardWidth, "Blocks", Value(meta, "blocks") + (blocksMax == "-" || blocksMax == "0" ? string.Empty : " / " + blocksMax));
            var mode = Value(meta, "mode");
            var faction = Value(meta, "faction");
            Card(x + 2 * (cardWidth + 0.015f), y, cardWidth, "Limits apply", ModeText(mode) + (mode == "PER_FACTION" && faction != "-" ? " [" + faction + "]" : string.Empty));
            y += 0.1f;

            Heading("Block limits", x, y, width, HeimdallPanelMessage.OpLimits);
            y += 0.04f;
            if (_limits == null)
            {
                return;
            }

            if (mode == "NONE")
            {
                Label("This world has no block limits. " + GridSize(Value(meta, "maxGridSize")), x, y + 0.01f, 0.7f, Muted);
                return;
            }

            // Two lists side by side: type limits (fullest first) and where the PCU goes.
            var half = (width - 0.02f) / 2f;
            var right = x + half + 0.02f;
            Label("TYPE LIMITS", x, y, 0.55f, Muted);
            Label("WHERE YOUR PCU GOES", right, y, 0.55f, Muted);
            y += 0.026f;
            var typeY = y;
            var gridY = y;
            var types = 0;
            var grids = 0;
            var visible = 12;
            for (var row = 0; row < _limits.Rows; row++)
            {
                var kind = _limits.Cell(row, 0);
                if (kind == "type" && types < visible)
                {
                    int used, limit;
                    int.TryParse(_limits.Cell(row, 3), out used);
                    int.TryParse(_limits.Cell(row, 4), out limit);
                    Rect(x, typeY, half, CompactRow - 0.003f, (types & 1) == 0 ? Surface : Back);
                    Label(_limits.Cell(row, 2), x + 0.006f, typeY + 0.005f, 0.58f, TextColor, false, half * 0.62f - 0.012f);
                    var full = limit > 0 && used >= limit;
                    Label(used + " / " + limit, x + half * 0.62f, typeY + 0.005f, 0.58f, full ? Bad : TextColor, false, half * 0.18f - 0.006f);
                    Bar(x + half * 0.8f, typeY - 0.002f, half * 0.18f, limit > 0 ? used * 100 / limit : 0, false);
                    typeY += CompactRow;
                    types++;
                }
                else if (kind == "grid" && grids < visible)
                {
                    Rect(right, gridY, half, CompactRow - 0.003f, (grids & 1) == 0 ? Surface : Back);
                    Label(_limits.Cell(row, 2), right + 0.006f, gridY + 0.005f, 0.58f, TextColor, false, half * 0.56f - 0.012f);
                    Label(_limits.Cell(row, 3) + " PCU", right + half * 0.56f, gridY + 0.005f, 0.58f, TextColor, false, half * 0.22f - 0.006f);
                    Label(_limits.Cell(row, 4) + " blocks", right + half * 0.78f, gridY + 0.005f, 0.58f, Muted, false, half * 0.22f - 0.004f);
                    gridY += CompactRow;
                    grids++;
                }
            }

            if (types == 0)
            {
                Label("No block type has a limit here.", x + 0.006f, typeY + 0.005f, 0.6f, Muted);
            }

            if (grids == 0)
            {
                Label("No grids count against your limit.", right + 0.006f, gridY + 0.005f, 0.6f, Muted);
            }

            Label(GridSize(Value(meta, "maxGridSize")) + " Counts come from the game itself.", x, Math.Max(typeY, gridY) + 0.012f, 0.55f, Muted);
        }

        private static string ModeText(string mode)
        {
            switch (mode)
            {
                case "GLOBALLY": return "World";
                case "PER_FACTION": return "Faction";
                case "PER_PLAYER": return "You";
                case "NONE": return "Off";
                default: return "-";
            }
        }

        private static string GridSize(string value)
        {
            return value == "0" || value == "-1" || value == "-" ? "Grids have no size limit." : "Max grid size: " + value + " blocks.";
        }

        // ---- Teleport -----------------------------------------------------

        private void DrawTeleport(float x, float y, float width)
        {
            var meta = HeimdallPanelMessage.ParseMeta(_spawn != null ? _spawn.Meta : null);
            var cardWidth = (width - 0.03f) / 3f;
            var set = Value(meta, "spawn") == "set";
            Card(x, y, cardWidth, "Spawn point", _spawn == null ? "-" : set ? Distance(Value(meta, "distanceM")) + " away" : "Not set up");
            Card(x + cardWidth + 0.015f, y, cardWidth, "Cooldown", Seconds(Value(meta, "cooldownSeconds")));
            Card(x + 2 * (cardWidth + 0.015f), y, cardWidth, "No hostiles within", Distance(Value(meta, "enemyClearanceM")));
            y += 0.1f;

            Heading("Teleport to spawn", x, y, width, HeimdallPanelMessage.OpSpawnInfo);
            y += 0.05f;
            if (_spawn == null)
            {
                return;
            }

            var ready = Value(meta, "ready") == "1";
            Label(_spawn.Text.Length > 0 ? _spawn.Text : set ? string.Empty : "This server has no spawn point to teleport to.", x, y, 0.72f, ready ? Good : Warn);
            y += 0.05f;
            if (set)
            {
                AddButton("Teleport to spawn", x, y, 0.16f, 0.04f, HeimdallPanelMessage.OpSpawn, null, ready);
                y += 0.065f;
            }

            Label("The server checks again when you press it:", x, y, 0.6f, Muted);
            Label("- you must be out of any seat, and alive on this server;", x, y + 0.03f, 0.6f, Muted);
            Label("- no hostile player may be within 1 km (an enemy faction, or a player with no faction);", x, y + 0.06f, 0.6f, Muted);
            Label("- your ships stay where they are.", x, y + 0.09f, 0.6f, Muted);
        }

        // ---- Faction ------------------------------------------------------

        private void DrawFaction(float x, float y, float width)
        {
            var meta = HeimdallPanelMessage.ParseMeta(_faction != null ? _faction.Meta : null);
            var inFaction = Value(meta, "inFaction") == "1";
            var cardWidth = (width - 0.03f) / 3f;
            Card(x, y, cardWidth, "Faction", inFaction ? "[" + Value(meta, "tag") + "]" : "-");
            Card(x + cardWidth + 0.015f, y, cardWidth, "Your role", inFaction ? Value(meta, "role") : "-");
            Card(x + 2 * (cardWidth + 0.015f), y, cardWidth, "Online", inFaction ? Value(meta, "online") + " / " + Value(meta, "members") : "-");
            y += 0.1f;

            Heading(inFaction ? Value(meta, "name") : "Faction", x, y, width, HeimdallPanelMessage.OpFaction);
            y += 0.04f;
            if (_faction == null)
            {
                return;
            }

            if (!inFaction)
            {
                Label(_faction.Text.Length > 0 ? _faction.Text : "You are not in a faction. Join or start one in the game's Factions screen.", x, y + 0.01f, 0.7f, Muted);
                return;
            }

            var requests = Value(meta, "joinRequests");
            if (requests != "0" && requests != "-")
            {
                Label(requests + " join request(s) waiting. Answer them in the game's Factions screen.", x, y, 0.6f, Warn);
                y += 0.03f;
            }

            var half = (width - 0.02f) / 2f;
            var right = x + half + 0.02f;
            Label("MEMBERS", x, y, 0.55f, Muted);
            Label("RELATIONS (player factions, not neutral)", right, y, 0.55f, Muted);
            y += 0.026f;
            var memberY = y;
            var relationY = y;
            var members = 0;
            var relations = 0;
            for (var row = 0; row < _faction.Rows; row++)
            {
                if (_faction.Cell(row, 0) == "member" && members < 13)
                {
                    var online = _faction.Cell(row, 3) == "1";
                    Rect(x, memberY, half, CompactRow - 0.003f, (members & 1) == 0 ? Surface : Back);
                    Rect(x + 0.006f, memberY + 0.009f, 0.006f, 0.01f, online ? Good : Muted);
                    Label(_faction.Cell(row, 1), x + 0.018f, memberY + 0.005f, 0.58f, online ? TextColor : Muted, false, half * 0.72f - 0.024f);
                    Label(_faction.Cell(row, 2), x + half * 0.72f, memberY + 0.005f, 0.58f, Muted, false, half * 0.28f - 0.006f);
                    memberY += CompactRow;
                    members++;
                }
                else if (_faction.Cell(row, 0) == "relation" && relations < 13)
                {
                    var war = _faction.Cell(row, 3) == "1";
                    Rect(right, relationY, half, CompactRow - 0.003f, (relations & 1) == 0 ? Surface : Back);
                    Label(_faction.Cell(row, 1), right + 0.006f, relationY + 0.005f, 0.58f, TextColor, false, half * 0.72f - 0.012f);
                    Label(_faction.Cell(row, 2), right + half * 0.72f, relationY + 0.005f, 0.58f, war ? Bad : Good, false, half * 0.28f - 0.006f);
                    relationY += CompactRow;
                    relations++;
                }
            }

            if (relations == 0)
            {
                Label("Neutral with every player faction.", right + 0.006f, relationY + 0.005f, 0.6f, Muted);
            }

            Label("Join, leave, war and peace stay in the game's own Factions screen.", x, Math.Max(memberY, relationY) + 0.012f, 0.55f, Muted);
        }

        // ---- Server rules -------------------------------------------------

        private void DrawRules(float x, float y, float width)
        {
            Heading("Server rules", x, y, width, HeimdallPanelMessage.OpRules);
            y += 0.04f;
            if (!string.IsNullOrEmpty(_motd))
            {
                var lines = HeimdallPanelText.Wrap(_motd, 0.6f, width - 0.02f, 4);
                Rect(x, y, width, 0.012f + lines.Count * 0.024f, Surface);
                Outline(x, y, width, 0.012f + lines.Count * 0.024f, Border);
                var lineY = y + 0.006f;
                foreach (var line in lines)
                {
                    Label(line, x + 0.01f, lineY, 0.6f, TextColor);
                    lineY += 0.024f;
                }

                y += 0.024f + lines.Count * 0.024f;
            }

            if (_rules == null)
            {
                return;
            }

            if (_rules.Rows == 0)
            {
                Label(_rules.Text.Length > 0 ? _rules.Text : "The server sent no settings.", x, y + 0.01f, 0.7f, Muted);
                return;
            }

            // Two columns of setting rows, with the group name when it changes.
            var half = (width - 0.02f) / 2f;
            var perColumn = (int)((Top + Height - 0.06f - y) / CompactRow);
            perColumn = Math.Max(4, perColumn);
            _scrollVisible = perColumn * 2;
            _scrollRows = _rules.Rows;
            string lastGroup = null;
            for (var i = 0; i < _scrollVisible && _scroll + i < _rules.Rows; i++)
            {
                var row = _scroll + i;
                var columnX = i < perColumn ? x : x + half + 0.02f;
                var rowY = y + (i % perColumn) * CompactRow;
                var group = _rules.Cell(row, 0);
                Rect(columnX, rowY, half, CompactRow - 0.003f, (i & 1) == 0 ? Surface : Back);
                Label(group != lastGroup || i == perColumn ? group.ToUpperInvariant() : string.Empty, columnX + 0.006f, rowY + 0.006f, 0.5f, Accent, false, half * 0.2f - 0.01f);
                Label(_rules.Cell(row, 1), columnX + half * 0.2f, rowY + 0.005f, 0.58f, TextColor, false, half * 0.4f - 0.006f);
                Label(_rules.Cell(row, 2), columnX + half * 0.6f, rowY + 0.005f, 0.58f, TextColor, false, half * 0.4f - 0.006f);
                lastGroup = group;
            }

            MoreRows(_rules.Rows, _scrollVisible, x, y + perColumn * CompactRow);
        }

        // ---- Backups ------------------------------------------------------

        private void DrawBackups(float x, float y, float width)
        {
            Heading("Backups", x, y, width, HeimdallPanelMessage.OpBackups);
            y += 0.04f;
            if (_backups == null)
            {
                // Not loaded, or backups are not running here (the page body says why).
                return;
            }

            // The server says whether it lets the panel restore (restore=1); without it the list still works.
            var restoreOpen = HeimdallPanelMessage.ParseMeta(_backups.Meta).ContainsKey("restore")
                && HeimdallPanelMessage.ParseMeta(_backups.Meta)["restore"] == "1";
            Label(restoreOpen ? "Your newest verified backups. A restore appears near you; each backup can be restored once, one restore every 10 minutes."
                : "Your newest verified backups. Restoring from the panel is off on this server; an admin can restore one for you.", x, y, 0.58f, Muted);
            y += 0.034f;
            Label("BACKUP", x, y, 0.55f, Muted);
            Label("GRID", x + width * 0.36f, y, 0.55f, Muted);
            Label("NOW", x + width * 0.68f, y, 0.55f, Muted);
            y += 0.026f;

            if (_backups.Rows == 0)
            {
                Label(_backups.Text.Length > 0 ? Clip(_backups.Text, 100) : "You have no backups.", x, y + 0.01f, 0.7f, Muted);
                return;
            }

            _scrollRows = _backups.Rows;
            for (var row = _scroll; row < _backups.Rows && row < _scroll + VisibleRows; row++)
            {
                Rect(x, y, width, RowHeight - 0.004f, (row & 1) == 0 ? Surface : Back);
                var id = _backups.Cell(row, 0);
                var name = _backups.Cell(row, 1);
                var gone = _backups.Cell(row, 2) == "1";
                Label(id, x + 0.006f, y + 0.007f, 0.6f, Muted, false, width * 0.36f - 0.012f);
                Label(name.Length > 0 ? name : "(unnamed)", x + width * 0.36f, y + 0.007f, 0.66f, TextColor, false, width * 0.32f - 0.006f);
                var statusRight = gone ? x + width - 0.086f : x + width - 0.006f;
                Label(gone ? (restoreOpen ? "Grid gone" : "Grid gone; ask an admin") : "Still in the world", x + width * 0.68f, y + 0.007f, 0.6f, gone ? Warn : Muted, false, statusRight - (x + width * 0.68f));
                if (gone && restoreOpen)
                {
                    AddButton("Restore", x + width - 0.08f, y + 0.003f, 0.075f, RowHeight - 0.01f, HeimdallPanelMessage.OpRestore, id, true).Name = name.Length > 0 ? name : id;
                }

                y += RowHeight;
            }

            MoreRows(_backups.Rows, VisibleRows, x, y);
        }

        // ---- Admin (staff) -------------------------------------------------

        private void DrawAdminPlayers(float x, float y, float width)
        {
            Heading("Players on this server", x, y, width, HeimdallPanelMessage.OpAdminPlayers);
            y += 0.04f;
            Label("Staff tools. Every action is checked against your rank and written to the audit log.", x, y, 0.58f, Muted);
            y += 0.032f;
            // L7-13: tools that need no player (say, save, plugin commands).
            y = DrawServerTools(x, y, width);
            var tools = HasPlayerTools();
            // With a Tools button the seat column gives way (the row's grids move left).
            var gridsAt = tools ? 0.44f : 0.62f;
            Label("PLAYER", x, y, 0.55f, Muted);
            Label("DISTANCE", x + width * 0.34f, y, 0.55f, Muted);
            if (!tools)
            {
                Label("SEAT", x + width * 0.44f, y, 0.55f, Muted);
            }

            Label("GRIDS", x + width * gridsAt, y, 0.55f, Muted);
            y += 0.026f;
            if (_adminPlayers == null)
            {
                return;
            }

            if (_adminPlayers.Rows == 0)
            {
                Label(_adminPlayers.Text.Length > 0 ? _adminPlayers.Text : "No players are on this server.", x, y + 0.01f, 0.7f, Muted);
                return;
            }

            _scrollRows = _adminPlayers.Rows;
            for (var row = _scroll; row < _adminPlayers.Rows && row < _scroll + VisibleRows; row++)
            {
                Rect(x, y, width, RowHeight - 0.004f, (row & 1) == 0 ? Surface : Back);
                var steam = _adminPlayers.Cell(row, 0);
                var name = _adminPlayers.Cell(row, 1);
                var faction = _adminPlayers.Cell(row, 2);
                var tag = faction.Length > 0 ? " [" + faction + "]" : string.Empty;
                var nameRoom = width * 0.34f - 0.012f;
                Label(HeimdallPanelText.Fit(name, 0.64f, nameRoom - HeimdallPanelText.Width(tag, 0.64f)) + tag, x + 0.006f, y + 0.007f, 0.64f, TextColor, false, nameRoom);
                var distance = _adminPlayers.Cell(row, 3);
                Label(distance == "-1" ? "-" : Distance(distance), x + width * 0.34f, y + 0.007f, 0.62f, TextColor, false, width * 0.1f - 0.006f);
                if (!tools)
                {
                    Label(_adminPlayers.Cell(row, 4), x + width * 0.44f, y + 0.007f, 0.6f, Muted, false, width * 0.18f - 0.006f);
                }

                Label(_adminPlayers.Cell(row, 6) + " (" + _adminPlayers.Cell(row, 8) + " PCU)", x + width * gridsAt, y + 0.007f, 0.6f, TextColor, false, width - (tools ? 0.235f : 0.16f) - width * gridsAt);
                AddButton("Grids", x + width - 0.15f, y + 0.003f, 0.07f, RowHeight - 0.01f, HeimdallPanelMessage.OpAdminGrids, steam, false);
                if (tools)
                {
                    AddButton("Tools", x + width - 0.225f, y + 0.003f, 0.07f, RowHeight - 0.01f, "staff-tools", steam, true).Name = name;
                }

                if (_adminPlayers.Cell(row, 5) == "1")
                {
                    AddButton("Teleport", x + width - 0.075f, y + 0.003f, 0.07f, RowHeight - 0.01f, HeimdallPanelMessage.OpAdminGoto, steam, true).Name = name;
                }

                y += RowHeight;
            }

            MoreRows(_adminPlayers.Rows, VisibleRows, x, y);
        }

        private void DrawAdminGrids(float x, float y, float width)
        {
            var meta = HeimdallPanelMessage.ParseMeta(_adminGrids.Meta);
            AddButton("< Back", x, y - 0.004f, 0.08f, 0.03f, "back", null, false);
            var counts = ": " + Value(meta, "grids") + " grids, " + Value(meta, "blocks") + " blocks, " + Value(meta, "pcu") + " PCU";
            Label(HeimdallPanelText.Fit(Value(meta, "name"), 0.72f, width - 0.1f - HeimdallPanelText.Width(counts, 0.72f)) + counts, x + 0.1f, y, 0.72f, TextColor, false, width - 0.1f);
            y += 0.045f;
            Label("NAME", x, y, 0.55f, Muted);
            Label("BLOCKS", x + width * 0.36f, y, 0.55f, Muted);
            Label("PCU", x + width * 0.46f, y, 0.55f, Muted);
            Label("FROM YOU", x + width * 0.56f, y, 0.55f, Muted);
            y += 0.026f;
            if (_adminGrids.Rows == 0)
            {
                Label(Clip(_adminGrids.Text, 100), x, y + 0.01f, 0.7f, Muted);
                return;
            }

            _scrollRows = _adminGrids.Rows;
            for (var row = _scroll; row < _adminGrids.Rows && row < _scroll + VisibleRows; row++)
            {
                Rect(x, y, width, RowHeight - 0.004f, (row & 1) == 0 ? Surface : Back);
                Label(_adminGrids.Cell(row, 1), x + 0.006f, y + 0.007f, 0.64f, TextColor, false, width * 0.36f - 0.012f);
                Label(_adminGrids.Cell(row, 2), x + width * 0.36f, y + 0.007f, 0.62f, TextColor);
                Label(_adminGrids.Cell(row, 3), x + width * 0.46f, y + 0.007f, 0.62f, TextColor);
                var distance = _adminGrids.Cell(row, 4);
                Label(distance == "-1" ? "-" : Distance(distance), x + width * 0.56f, y + 0.007f, 0.62f, TextColor);
                AddButton("Info", x + width - 0.075f, y + 0.003f, 0.07f, RowHeight - 0.01f, HeimdallPanelMessage.OpAdminInspect, _adminGrids.Cell(row, 0), false);
                y += RowHeight;
            }

            MoreRows(_adminGrids.Rows, VisibleRows, x, y);
        }

        // ---- PvE badge (L7-07b) ---------------------------------------------

        /// <summary>The badge's words for off, cluster, node or zone:id (empty: no badge).</summary>
        public static string PveWords(string pve)
        {
            switch (pve)
            {
                case "cluster": return "PvE: whole cluster";
                case "node": return "PvE: this server";
                default: return pve != null && pve.StartsWith("zone:", StringComparison.Ordinal) ? "PvE zone: " + pve.Substring(5) : string.Empty;
            }
        }

        /// <summary>The line on My grids, in plain words.</summary>
        public static string PveLine(string pve)
        {
            switch (pve)
            {
                case "cluster": return "This cluster is PvE: players can't damage other players or their grids.";
                case "node": return "This server is PvE: players can't damage other players or their grids.";
                default: return pve != null && pve.StartsWith("zone:", StringComparison.Ordinal)
                    ? "You are in a PvE zone (" + pve.Substring(5) + "): players can't damage other players or their grids here."
                    : string.Empty;
            }
        }

        /// <summary>A green pill left of <paramref name="right"/> in the header, while the server says the player is in PvE.</summary>
        private void DrawPveBadge(float right, float y)
        {
            var words = PveWords(_pve);
            if (words.Length == 0)
            {
                return;
            }

            var w = Math.Min(0.2f, HeimdallPanelText.Width(words, 0.6f) + 0.02f);
            Rect(right - w, y, w, 0.03f, Surface);
            Outline(right - w, y, w, 0.03f, Good);
            Label(words, right - w + 0.01f, y + 0.006f, 0.6f, Good, false, w - 0.016f);
        }

        // ---- Games (arcade wallet, read-only) -------------------------------

        private DateTime _gamesRefreshUtc = DateTime.MaxValue;
        private const int GamesShown = 6;
        private const int HistoryShown = 6;

        private void DrawGames(float x, float y, float width)
        {
            if (_gameView != null)
            {
                // L7-14: a game's play view takes the page.
                DrawGameView(x, y, width);
                return;
            }

            var meta = HeimdallPanelMessage.ParseMeta(_games != null ? _games.Meta : null);
            var cardWidth = (width - 0.03f) / 3f;
            Card(x, y, cardWidth, "Your chips", _games == null ? "-" : Chips(Value(meta, "balance")));
            Card(x + cardWidth + 0.015f, y, cardWidth, "Free / bought", _games == null ? "-" : Value(meta, "free") + " / " + Value(meta, "bought"));
            var gift = Value(meta, "dailyGift");
            Card(x + 2 * (cardWidth + 0.015f), y, cardWidth, "Daily gift", _games == null || gift == "-" || gift == "0" ? "-" : Value(meta, "giftToday") == "1" ? "Claimed today" : Chips(gift));
            y += 0.1f;
            // Play money only: no prices, no buy or cash-out buttons on this page.
            Label("Chips are arcade play money. They are not real money and cannot be bought with real money.", x, y, 0.58f, Muted);
            y += 0.03f;
            if (DateTime.UtcNow >= _gamesRefreshUtc && !_session.Waiting(HeimdallPanelMessage.OpGames))
            {
                _gamesRefreshUtc = DateTime.MaxValue;
                _session.Send(HeimdallPanelMessage.OpGames, new string[0]);
            }

            if (_games == null)
            {
                return;
            }

            if (_games.Text.Length > 0)
            {
                Label(Clip(_games.Text, 100), x, y, 0.62f, Warn);
                y += 0.03f;
            }

            for (var row = 0; row < _games.Rows; row++)
            {
                if (_games.Cell(row, 0) == "notice")
                {
                    Label(Clip(_games.Cell(row, 1), 110), x, y, 0.6f, Warn);
                    y += 0.026f;
                }
            }

            Heading("Games", x, y, width, HeimdallPanelMessage.OpGames);
            // L8: the owner's weekly prize switch, when the server says (an older arcade does not).
            var prizes = Value(meta, "prizes");
            if (prizes == "on" || prizes == "off")
            {
                Label("Prizes this week: " + prizes, x + width * 0.42f, y + 0.006f, 0.62f, prizes == "on" ? Good : Muted, false, width * 0.58f - 0.09f);
            }

            y += 0.04f;
            // L7-14: every game, a page at a time; an open game has a Play button.
            y = DrawGamesList(x, y, width);

            var shown = 0;

            y += 0.012f;
            Label("RECENT CHIPS", x, y, 0.55f, Muted);
            y += 0.026f;
            shown = 0;
            var now = (long)(DateTime.UtcNow - new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalMilliseconds;
            for (var row = 0; row < _games.Rows && shown < HistoryShown; row++)
            {
                if (_games.Cell(row, 0) != "history")
                {
                    continue;
                }

                long at;
                long.TryParse(_games.Cell(row, 1), out at);
                long amount;
                long.TryParse(_games.Cell(row, 3), out amount);
                Label(at > 0 ? Span(now - at) + " ago" : "-", x + 0.006f, y + 0.004f, 0.6f, Muted);
                Label(GamesKind(_games.Cell(row, 2)), x + width * 0.22f, y + 0.004f, 0.6f, TextColor, false, width * 0.33f - 0.006f);
                Label((amount > 0 ? "+" : string.Empty) + amount.ToString("N0", System.Globalization.CultureInfo.InvariantCulture), x + width * 0.55f, y + 0.004f, 0.6f, amount >= 0 ? Good : Bad);
                Label("= " + Chips(_games.Cell(row, 4)), x + width * 0.7f, y + 0.004f, 0.6f, Muted);
                y += 0.028f;
                shown++;
            }

            if (shown == 0)
            {
                Label("No chip changes yet.", x, y, 0.6f, Muted);
            }
        }

        /// <summary>"1,250 chips".</summary>
        private static string Chips(string value)
        {
            long chips;
            return long.TryParse(value, out chips) ? chips.ToString("N0", System.Globalization.CultureInfo.InvariantCulture) + (chips == 1 ? " chip" : " chips") : value;
        }

        /// <summary>L8's ledger kinds in plain words.</summary>
        public static string GamesKind(string kind)
        {
            if (kind == "grant.daily")
            {
                return "Daily gift";
            }

            if (kind == "buy.void")
            {
                return "Purchase voided";
            }

            if (kind == "sell.release")
            {
                return "Cash-out returned";
            }

            if (kind == "buy" || kind.StartsWith("buy.", StringComparison.Ordinal))
            {
                return "Bought";
            }

            if (kind == "sell" || kind.StartsWith("sell.", StringComparison.Ordinal))
            {
                return "Cashed out";
            }

            if (kind.StartsWith("admin.", StringComparison.Ordinal))
            {
                return "Staff adjustment";
            }

            if (kind.StartsWith("debt.", StringComparison.Ordinal))
            {
                return "Debt";
            }

            return kind.Length == 0 ? "Change" : Clip(kind, 20);
        }

        // ---- Kits ---------------------------------------------------------

        private const int KitColumns = 4;
        private const float KitTileHeight = 0.2f;
        private const float KitGap = 0.012f;

        private void DrawKits(float x, float y, float width)
        {
            var meta = HeimdallPanelMessage.ParseMeta(_kits != null ? _kits.Meta : null);
            var cardWidth = (width - 0.03f) / 3f;
            var balance = Value(meta, "balance");
            Card(x, y, cardWidth, "Your balance", balance == "-" || balance == "-1" ? "-" : Credits(balance));
            Card(x + cardWidth + 0.015f, y, cardWidth, "Kits", Value(meta, "tiles"));
            Card(x + 2 * (cardWidth + 0.015f), y, cardWidth, "Your rank", Value(meta, "rank"));
            y += 0.1f;
            Heading("Kits", x, y, width, HeimdallPanelMessage.OpKits);
            y += 0.04f;

            if (DateTime.UtcNow >= _kitsRefreshUtc && !_session.Waiting(HeimdallPanelMessage.OpKits))
            {
                _kitsRefreshUtc = DateTime.MaxValue;
                _session.Send(HeimdallPanelMessage.OpKits, new string[0]);
            }

            if (_kits == null)
            {
                return;
            }

            if (_kits.Rows == 0)
            {
                Label(Clip(_kits.Text.Length > 0 ? _kits.Text : "There are no kits for you on this server.", 100), x, y + 0.01f, 0.7f, Muted);
                return;
            }

            long serverNow;
            long.TryParse(Value(meta, "nowUnixMs"), out serverNow);
            var now = serverNow + (long)(DateTime.UtcNow - _kitsAtUtc).TotalMilliseconds;
            long balanceValue;
            if (!long.TryParse(balance, out balanceValue))
            {
                balanceValue = -1;
            }

            var tileWidth = (width - (KitColumns - 1) * KitGap) / KitColumns;
            var bottom = Top + Height - 0.06f;
            var visibleRows = Math.Max(1, (int)((bottom - y + KitGap) / (KitTileHeight + KitGap)));
            var tileRows = (_kits.Rows + KitColumns - 1) / KitColumns;
            _scrollRows = tileRows;
            _scrollVisible = visibleRows;
            var iconAsked = false;
            for (var r = 0; r < visibleRows && _scroll + r < tileRows; r++)
            {
                for (var c = 0; c < KitColumns; c++)
                {
                    var row = (_scroll + r) * KitColumns + c;
                    if (row >= _kits.Rows)
                    {
                        break;
                    }

                    var tx = x + c * (tileWidth + KitGap);
                    var ty = y + r * (KitTileHeight + KitGap);
                    iconAsked |= DrawKitTile(row, tx, ty, tileWidth, now, balanceValue, iconAsked);
                }
            }

            if (tileRows > visibleRows)
            {
                Label("Kit rows " + (_scroll + 1) + "-" + Math.Min(tileRows, _scroll + visibleRows) + " of " + tileRows + " (scroll for more)", x, bottom + 0.004f, 0.55f, Muted);
            }
        }

        /// <summary>One tile. True when it asked the server for its picture (one request at a time).</summary>
        private bool DrawKitTile(int row, float x, float y, float width, long now, long balance, bool iconAsked)
        {
            var id = _kits.Cell(row, 0);
            var revision = _kits.Cell(row, 1);
            var title = _kits.Cell(row, 2);
            long price;
            long.TryParse(_kits.Cell(row, 4), out price);
            var state = _kits.Cell(row, 5);
            var season = _kits.Cell(row, 7);
            var dim = state == "coming-soon" || state == "locked" || state == "claimed";
            Rect(x, y, width, KitTileHeight, Surface);
            Outline(x, y, width, KitTileHeight, state == "available" ? Accent : Border);

            // The picture: the kit's own icon, else its first item's sprite, else a ship.
            var side = width * 0.36f;
            var picX = x + 0.008f;
            var picY = y + 0.01f;
            var asked = DrawKitPicture(row, id, revision, picX, picY, side, dim, iconAsked);

            var textX = picX + side + 0.008f;
            var textRoom = x + width - textX - 0.006f;
            var inner = width - 0.016f;
            var titleLines = HeimdallPanelText.Wrap(title, 0.62f, textRoom, 2);
            for (var i = 0; i < titleLines.Count; i++)
            {
                Label(titleLines[i], textX, y + 0.01f + i * 0.019f, 0.62f, dim ? Muted : TextColor, false, textRoom);
            }

            var priceY = y + 0.016f + titleLines.Count * 0.019f;
            Label(price <= 0 ? "Free" : Credits(price.ToString()), textX, priceY, 0.62f, price <= 0 ? Good : Accent, false, textRoom);
            var cooldown = _kits.Cell(row, 14);
            long cooldownSeconds;
            var cooldownY = priceY + 0.022f;
            Label(cooldown == "once" ? "Once" : long.TryParse(cooldown, out cooldownSeconds) && cooldownSeconds > 0 ? "Every " + Span(cooldownSeconds * 1000) : "No cooldown", textX, cooldownY, 0.5f, Muted, false, textRoom);
            // What is in it: under the picture, or under the cooldown line when a two-line title pushes it lower.
            var itemsY = Math.Max(y + 0.01f + side * _aspect + 0.006f, cooldownY + MinScale * HeimdallPanelText.LineHeight + 0.004f);
            Label(_kits.Cell(row, 13), x + 0.008f, itemsY, 0.5f, Muted, false, inner);

            var lineY = y + KitTileHeight - 0.04f;
            long next;
            switch (state)
            {
                case "available":
                    var claim = AddButton(price > 0 ? "Claim" : "Claim free", x + 0.008f, lineY, width - 0.016f, 0.032f, HeimdallPanelMessage.OpKitClaim, id, true);
                    claim.Arg2 = revision;
                    claim.Name = title;
                    claim.Price = price;
                    break;
                case "unaffordable":
                    Label("Needs " + Credits((price - Math.Max(0, balance)).ToString()) + " more", x + 0.008f, lineY + 0.006f, 0.56f, Bad, false, inner);
                    break;
                case "coming-soon":
                    long.TryParse(_kits.Cell(row, 8), out next);
                    Label("Opens in " + Span(next - now), x + 0.008f, lineY + 0.006f, 0.56f, Warn, false, inner);
                    RefreshAt(next, now);
                    break;
                case "cooldown":
                    long.TryParse(_kits.Cell(row, 6), out next);
                    Label("Ready in " + Span(next - now), x + 0.008f, lineY + 0.006f, 0.56f, Warn, false, inner);
                    RefreshAt(next, now);
                    break;
                case "claimed":
                    Label("Claimed (once only)", x + 0.008f, lineY + 0.006f, 0.56f, Muted, false, inner);
                    break;
                case "locked":
                    Label("For rank " + _kits.Cell(row, 15) + " and above", x + 0.008f, lineY + 0.006f, 0.56f, Muted, false, inner);
                    break;
                case "pending":
                    Label("Delivering...", x + 0.008f, lineY + 0.006f, 0.56f, Accent, false, inner);
                    break;
                default:
                    Label(state, x + 0.008f, lineY + 0.006f, 0.56f, Muted, false, inner);
                    break;
            }

            // Seasonal: when it closes (grace is the last chance).
            if (season == "open" || season == "grace")
            {
                long.TryParse(_kits.Cell(row, season == "grace" ? 10 : 9), out next);
                if (next > now)
                {
                    Label((season == "grace" ? "Last chance: " : "Season ends in ") + Span(next - now), x + 0.008f, lineY - 0.024f, 0.5f, season == "grace" ? Bad : Warn, false, inner);
                }
            }

            return asked;
        }

        private bool DrawKitPicture(int row, string id, string revision, float x, float y, float side, bool dim, bool iconAsked)
        {
            var height = side * _aspect;
            Rect(x, y, side, height, Back);
            var key = id + ":" + revision;
            List<Run> runs;
            if (_kits.Cell(row, 11) == "1")
            {
                if (_icons.TryGetValue(key, out runs))
                {
                    var cellW = side / KitIconSize;
                    var cellH = height / KitIconSize;
                    foreach (var run in runs)
                    {
                        Rect(x + run.X * cellW, y + run.Y * cellH, run.Length * cellW + 0.0004f, cellH + 0.0004f, dim ? run.Color * 0.5f : run.Color);
                    }

                    return false;
                }

                if (!_noIcon.Contains(key))
                {
                    var asked = false;
                    if (!iconAsked && !_session.Waiting(HeimdallPanelMessage.OpKitIcon))
                    {
                        asked = _session.Send(HeimdallPanelMessage.OpKitIcon, new[] { id, revision });
                    }

                    Label("...", x + side / 2f, y + height / 2f - 0.01f, 0.6f, Muted, true);
                    return asked;
                }
            }

            var item = _kits.Cell(row, 12);
            if (item.Length > 0)
            {
                var sprite = "MyObjectBuilder_" + item;
                bool available;
                if (!_sprites.TryGetValue(sprite, out available))
                {
                    available = MyScreenSpaceSprite.IsMaterialAvailable(MyStringId.GetOrCompute(sprite));
                    _sprites[sprite] = available;
                }

                if (available)
                {
                    MyScreenSpaceSprite.Draw(MyStringId.GetOrCompute(sprite), new Vector2(x, y), new Vector2(side, height), dim ? Muted : Color.White,
                        MyGuiDrawAlignEnum.HORISONTAL_LEFT_AND_VERTICAL_TOP, 0f, MyScreenSpaceLayer.AboveHud);
                    return false;
                }
            }

            DrawShip(x, y, side, height, dim ? Muted : Accent);
            return false;
        }

        /// <summary>A generic ship, from rectangles: hull, cockpit, wings, engines.</summary>
        private void DrawShip(float x, float y, float w, float h, Color color)
        {
            Rect(x + w * 0.42f, y + h * 0.15f, w * 0.16f, h * 0.62f, color);
            Rect(x + w * 0.45f, y + h * 0.08f, w * 0.10f, h * 0.12f, TextColor);
            Rect(x + w * 0.18f, y + h * 0.48f, w * 0.64f, h * 0.12f, color);
            Rect(x + w * 0.14f, y + h * 0.40f, w * 0.08f, h * 0.28f, color);
            Rect(x + w * 0.78f, y + h * 0.40f, w * 0.08f, h * 0.28f, color);
            Rect(x + w * 0.40f, y + h * 0.77f, w * 0.07f, h * 0.10f, Warn);
            Rect(x + w * 0.53f, y + h * 0.77f, w * 0.07f, h * 0.10f, Warn);
        }

        private const int KitIconSize = 24;

        /// <summary>The server's 24 rows of "rrggbbaa" into runs of one colour (near-transparent cells skipped).</summary>
        private static List<Run> Runs(PanelResponse response)
        {
            var runs = new List<Run>();
            for (var y = 0; y < response.Rows && y < KitIconSize; y++)
            {
                var line = response.Cell(y, 0);
                var start = -1;
                var current = Color.Transparent;
                for (var x = 0; x <= KitIconSize; x++)
                {
                    var color = Color.Transparent;
                    var have = false;
                    if (x < KitIconSize && line.Length >= (x + 1) * 8)
                    {
                        int r, g, b, a;
                        if (Hex(line, x * 8, out r) && Hex(line, x * 8 + 2, out g) && Hex(line, x * 8 + 4, out b) && Hex(line, x * 8 + 6, out a) && a >= 24)
                        {
                            // 4 bits a channel: neighbours merge into longer runs.
                            color = new Color(r & 0xF0, g & 0xF0, b & 0xF0, 255);
                            have = true;
                        }
                    }

                    if (start >= 0 && (!have || color != current))
                    {
                        runs.Add(new Run { X = start, Y = y, Length = x - start, Color = current });
                        start = -1;
                    }

                    if (have && start < 0)
                    {
                        start = x;
                        current = color;
                    }
                }
            }

            return runs;
        }

        private static bool Hex(string text, int at, out int value)
        {
            return int.TryParse(text.Substring(at, 2), System.Globalization.NumberStyles.HexNumber, System.Globalization.CultureInfo.InvariantCulture, out value);
        }

        /// <summary>When a countdown has passed, read the tiles again (at most every 5 s).</summary>
        private void RefreshAt(long target, long now)
        {
            if (target > 0 && target <= now && (DateTime.UtcNow - _kitsAtUtc).TotalSeconds > 5 && _kitsRefreshUtc == DateTime.MaxValue)
            {
                _kitsRefreshUtc = DateTime.UtcNow;
            }
        }

        private string PaidQuestion(Button button)
        {
            long balance;
            var known = long.TryParse(Meta(_kits, "balance"), out balance) && balance >= 0;
            return "Claim " + Clip(button.Name, 24) + " for " + Credits(button.Price.ToString()) + "?"
                + (known ? " Balance " + Credits(balance.ToString()) + ", after " + Credits((balance - button.Price).ToString()) + "." : string.Empty);
        }

        private static string Meta(PanelResponse response, string key)
        {
            if (response == null)
            {
                return string.Empty;
            }

            string value;
            return HeimdallPanelMessage.ParseMeta(response.Meta).TryGetValue(key, out value) ? value : string.Empty;
        }

        /// <summary>"12,000 SC".</summary>
        private static string Credits(string value)
        {
            long credits;
            return long.TryParse(value, out credits) ? credits.ToString("N0", System.Globalization.CultureInfo.InvariantCulture) + " SC" : value;
        }

        /// <summary>"2 d 4 h", "3 h 10 min", "5 min", "40 s".</summary>
        public static string Span(long ms)
        {
            if (ms <= 0)
            {
                return "now";
            }

            var seconds = ms / 1000;
            if (seconds < 60)
            {
                return Math.Max(1, seconds) + " s";
            }

            var minutes = seconds / 60;
            if (minutes < 60)
            {
                return minutes + " min";
            }

            var hours = minutes / 60;
            if (hours < 24)
            {
                return hours + " h" + (minutes % 60 > 0 ? " " + minutes % 60 + " min" : string.Empty);
            }

            return hours / 24 + " d" + (hours % 24 > 0 ? " " + hours % 24 + " h" : string.Empty);
        }

        // ---- Welcome and the tour (0.2.0) -----------------------------------

        private const float CardHeight = 0.17f;

        /// <summary>The tour card: a running tour, or the server's offer on the Welcome page.</summary>
        private bool CardVisible
        {
            get { return _tourStep >= 0 || _page == PageWelcome && _tourOffer && _welcome != null; }
        }

        /// <summary>A page's text or button whose bottom is under the tour card is not drawn.</summary>
        private bool Covered(float x, float bottom)
        {
            return !_drawingCover && x >= Left + SidebarWidth && bottom > _coverTop;
        }

        /// <summary>The panel opened on join: the Welcome page with the server's answer.</summary>
        public void ShowWelcome(PanelResponse response)
        {
            _page = PageWelcome;
            _profile = null;
            _confirm = null;
            _scroll = 0;
            Deliver(response);
        }

        private void DrawWelcome(float x, float y, float width)
        {
            Heading("Welcome", x, y, width, HeimdallPanelMessage.OpWelcome);
            y += 0.04f;
            if (DateTime.UtcNow >= _welcomeRefreshUtc && !_session.Waiting(HeimdallPanelMessage.OpWelcome))
            {
                _welcomeRefreshUtc = DateTime.MaxValue;
                _session.Send(HeimdallPanelMessage.OpWelcome, new string[0]);
            }

            if (_welcome == null)
            {
                // Not loaded, or the server has no welcome (the page body says why).
                return;
            }

            // The owner's welcome and rules text (L5's motd) as lines, each wrapped to the page.
            var lines = new List<KeyValuePair<int, string>>();
            for (var row = 0; row < _welcome.Rows; row++)
            {
                if (_welcome.Cell(row, 0) != "motd")
                {
                    continue;
                }

                if (lines.Count == 0)
                {
                    lines.Add(new KeyValuePair<int, string>(0, "WELCOME AND RULES"));
                }

                var text = _welcome.Cell(row, 1);
                if (text.Length == 0)
                {
                    lines.Add(new KeyValuePair<int, string>(2, string.Empty));
                    continue;
                }

                foreach (var line in HeimdallPanelText.Wrap(text, WelcomeScale, width - 0.01f, 8))
                {
                    lines.Add(new KeyValuePair<int, string>(1, line));
                }
            }

            if (lines.Count > 0)
            {
                lines.Add(new KeyValuePair<int, string>(2, string.Empty));
                lines.Add(new KeyValuePair<int, string>(3, "This world's settings (speeds, limits, combat) are on the Server rules page."));
            }

            if (lines.Count == 0)
            {
                var none = Meta(_welcome, "state") == "ready" ? "The owner has not written a welcome message or rules yet." : _welcome.Text;
                foreach (var line in HeimdallPanelText.Wrap(none.Length > 0 ? none : "Nothing to show yet.", 0.7f, width, 3))
                {
                    Label(line, x, y + 0.01f, 0.7f, Muted, false, width);
                    y += 0.028f;
                }

                Label("Server rules lists this world's settings.", x, y + 0.02f, 0.6f, Muted, false, width);
                return;
            }

            const float Step = 0.025f;
            var bottom = Math.Min(_coverTop, Top + Height - 0.045f) - 0.03f;
            var visible = Math.Max(3, (int)((bottom - y) / Step));
            _scrollVisible = visible;
            _scrollRows = lines.Count;
            for (var i = 0; i < visible && _scroll + i < lines.Count; i++)
            {
                var line = lines[_scroll + i];
                if (line.Key == 0)
                {
                    Label(line.Value, x, y + i * Step + 0.004f, 0.55f, Accent, false, width);
                }
                else if (line.Key == 1)
                {
                    Label(line.Value, x, y + i * Step, WelcomeScale, TextColor, false, width);
                }
                else if (line.Key == 3)
                {
                    Label(line.Value, x, y + i * Step, 0.6f, Muted, false, width);
                }
            }

            MoreRows(lines.Count, visible, x, y + visible * Step);
        }

        private const float WelcomeScale = 0.64f;

        /// <summary>The tour's steps: the pages a new player needs, Games only when the server has it on.</summary>
        private void BuildTour()
        {
            _tour.Clear();
            _tour.Add(new TourStep { Page = PageWelcome, Title = "The player panel", Text = "This is the Heimdall player panel. Type !panel in chat to open it any time. Next shows each page; the Tutorial button replays this tour." });
            _tour.Add(new TourStep { Page = PageGrids, Title = "My grids", Text = "Your ships and stations, with blocks, PCU and distance. Ping marks one on your HUD, Profile shows what it costs the server, and Fix ship reloads a stuck ship when the server allows it." });
            _tour.Add(new TourStep { Page = PageKits, Title = "Kits", Text = "Kits you can claim on this server, with their price and cooldown." });
            _tour.Add(new TourStep { Page = PageTeleport, Title = "Teleport", Text = "Go back to the server's spawn point when it is set and no hostile player is within 1 km. Your ships stay where they are." });
            _tour.Add(new TourStep { Page = PageFaction, Title = "Faction", Text = "Your faction: who is online, and its relations with other factions." });
            _tour.Add(new TourStep { Page = PageRules, Title = "Server rules", Text = "This world's settings: speeds, limits, combat and cleanup." });
            _tour.Add(new TourStep { Page = PageBackups, Title = "Backups", Text = "Your newest verified ship backups. If a ship is lost, you can restore it near you where the server allows it; each backup can be restored once." });
            if (_gamesOpen)
            {
                _tour.Add(new TourStep { Page = PageGames, Title = "Games", Text = "The arcade: your play tokens and the games on this server. Tokens are play money only." });
            }
        }

        /// <summary>The card's buttons and the Tutorial button. False for any other op.</summary>
        private bool TourClick(string op)
        {
            switch (op)
            {
                case "none":
                    return true;
                case "tutorial":
                    // With the offer still open, this is the offered tour (its end is recorded).
                    StartTour(_tourOffer);
                    return true;
                case "tour-start":
                    StartTour(true);
                    return true;
                case "tour-next":
                    if (_tourStep >= 0 && _tourStep >= _tour.Count - 1)
                    {
                        EndTour("finish");
                    }
                    else if (_tourStep >= 0)
                    {
                        _tourStep++;
                        TourPage();
                    }

                    return true;
                case "tour-back":
                    if (_tourStep > 0)
                    {
                        _tourStep--;
                        TourPage();
                    }

                    return true;
                case "tour-skip":
                    if (_tourStep >= 0)
                    {
                        EndTour("skip");
                    }
                    else
                    {
                        // Not now: nothing is recorded (L5 offers the tour on a first join only; Tutorial shows it any time).
                        _tourOffer = false;
                        SetStatus("Tour skipped. The Tutorial button shows it any time.", Muted);
                    }

                    return true;
                case "tour-never":
                    EndTour("never");
                    return true;
                case "tour-end":
                    EndTour("end");
                    return true;
                default:
                    return false;
            }
        }

        private void StartTour(bool offered)
        {
            BuildTour();
            _tourOffer = false;
            _tourOffered = offered;
            _confirm = null;
            _tourStep = 0;
            TourPage();
        }

        private void TourPage()
        {
            var page = _tour[_tourStep].Page;
            if (page != _page || _profile != null || _adminGrids != null)
            {
                _adminGrids = null;
                ShowPage(page);
            }
        }

        /// <summary>
        /// finish: the offered tour is recorded as done. never: Don't show again is recorded.
        /// skip and end record nothing (Skip is "not now"; a replay records nothing).
        /// </summary>
        private void EndTour(string how)
        {
            var offered = _tourOffered;
            _tourStep = -1;
            _tourOffered = false;
            _tourOffer = false;
            _tour.Clear();
            if (how == "never" || how == "finish" && offered)
            {
                _session.Send(HeimdallPanelMessage.OpTour, new[] { how == "never" ? "never" : "done" });
            }

            switch (how)
            {
                case "finish":
                    SetStatus("Tour finished. The Tutorial button replays it.", Good);
                    break;
                case "never":
                    SetStatus("The tour will not be offered again. The Tutorial button replays it.", Muted);
                    break;
                case "skip":
                    SetStatus("Tour skipped. The Tutorial button shows it any time.", Muted);
                    break;
                default:
                    SetStatus("Tour ended.", Muted);
                    break;
            }
        }

        /// <summary>The tour card, in the status line's place: a step of the tour, or the offer to take it.</summary>
        private void DrawTourCard(float x, float width)
        {
            _drawingCover = true;
            try
            {
                var top = Top + Height - CardHeight;
                var cardLeft = Left + SidebarWidth + 0.0015f;
                Rect(cardLeft, top, Left + Width - 0.0015f - cardLeft, CardHeight - 0.0015f, Surface);
                Rect(cardLeft, top, Left + Width - 0.0015f - cardLeft, 0.002f, Accent);
                string title;
                string text;
                if (_tourStep >= 0)
                {
                    var step = _tour[_tourStep];
                    title = "Tour " + (_tourStep + 1) + " of " + _tour.Count + ": " + step.Title;
                    text = step.Text;
                }
                else
                {
                    title = "New here?";
                    text = "Take a one-minute tour of the panel's pages. The Tutorial button at the bottom left shows it any time.";
                }

                Label(title, x, top + 0.014f, 0.75f, Accent, false, width);
                var lineY = top + 0.048f;
                foreach (var line in HeimdallPanelText.Wrap(text, 0.64f, width, 3))
                {
                    Label(line, x, lineY, 0.64f, TextColor, false, width);
                    lineY += 0.025f;
                }

                var buttonY = top + 0.125f;
                var right = x + width;
                if (_tourStep >= 0)
                {
                    var last = _tourStep >= _tour.Count - 1;
                    AddButton(last ? "Finish" : "Next", right - 0.08f, buttonY, 0.08f, 0.032f, "tour-next", null, true);
                    if (_tourStep > 0)
                    {
                        AddButton("Back", right - 0.165f, buttonY, 0.075f, 0.032f, "tour-back", null, false);
                    }

                    if (_tourOffered)
                    {
                        AddButton("Skip", x, buttonY, 0.07f, 0.032f, "tour-skip", null, false);
                        AddButton("Don't show again", x + 0.08f, buttonY, 0.14f, 0.032f, "tour-never", null, false);
                    }
                    else
                    {
                        AddButton("End tour", x, buttonY, 0.09f, 0.032f, "tour-end", null, false);
                    }
                }
                else
                {
                    AddButton("Start tour", right - 0.1f, buttonY, 0.1f, 0.032f, "tour-start", null, true);
                    AddButton("Skip", x, buttonY, 0.07f, 0.032f, "tour-skip", null, false);
                    AddButton("Don't show again", x + 0.08f, buttonY, 0.14f, 0.032f, "tour-never", null, false);
                }
            }
            finally
            {
                _drawingCover = false;
            }
        }

        // ---- pieces ---------------------------------------------------------

        private void MoreRows(int rows, int visible, float x, float y)
        {
            if (rows > visible)
            {
                Label("Rows " + (_scroll + 1) + "-" + Math.Min(rows, _scroll + visible) + " of " + rows + " (scroll for more)", x, y + 0.006f, 0.55f, Muted);
            }
        }

        private void Bar(float x, float y, float width, int percent, bool label = true)
        {
            var clamped = Math.Max(0, Math.Min(100, percent));
            var barWidth = width * clamped / 100f;
            Rect(x, y + 0.009f, Math.Max(0.002f, barWidth), RowHeight - 0.024f, percent >= 100 ? Bad : percent >= 80 ? Warn : Accent);
            if (label)
            {
                Label(percent + "%", x + barWidth + 0.006f, y + 0.006f, 0.58f, Muted);
            }
        }

        private void Card(float x, float y, float width, string title, string value)
        {
            Rect(x, y, width, 0.08f, Surface);
            Outline(x, y, width, 0.08f, Border);
            Label(title.ToUpperInvariant(), x + 0.01f, y + 0.012f, 0.55f, Muted, false, width - 0.02f);
            Label(value, x + 0.01f, y + 0.036f, 1.0f, TextColor, false, width - 0.02f);
        }

        private Button AddButton(string text, float x, float y, float width, float height, string op, string arg, bool primary)
        {
            if (Covered(x, y + height))
            {
                // Under the tour card: neither drawn nor clickable.
                return new Button { Op = op, Arg = arg };
            }

            Vector2 cursor;
            var hover = MyScreenSpace.TryGetCursorPosition(out cursor) && cursor.X >= x && cursor.X <= x + width && cursor.Y >= y && cursor.Y <= y + height;
            Rect(x, y, width, height, primary ? (hover ? Accent : Border) : (hover ? SurfaceHover : Surface));
            Outline(x, y, width, height, primary ? Accent : Border);
            Label(text, x + width / 2f, y + height / 2f - 0.009f, 0.6f, primary && hover ? Back : TextColor, true, width - 0.008f);
            var button = new Button { Min = new Vector2(x, y), Max = new Vector2(x + width, y + height), Op = op, Arg = arg };
            if (_tourStep < 0 || _drawingCover || op == "close")
            {
                // During the tour only the card's buttons and Close answer: a page's own buttons are shown, not live.
                _buttons.Add(button);
            }

            return button;
        }

        private void Rect(float x, float y, float width, float height, Color color)
        {
            MyScreenSpaceSprite.Draw(_square, new Vector2(x, y), new Vector2(width, height), color,
                MyGuiDrawAlignEnum.HORISONTAL_LEFT_AND_VERTICAL_TOP, 0f, MyScreenSpaceLayer.AboveHud);
        }

        private void Outline(float x, float y, float width, float height, Color color)
        {
            const float t = 0.0012f;
            Rect(x, y, width, t, color);
            Rect(x, y + height - t, width, t, color);
            Rect(x, y, t, height, color);
            Rect(x + width - t, y, t, height, color);
        }

        /// <summary>No text is drawn smaller than this: 11.5 px tall at 720p (L7-07).</summary>
        private const float MinScale = 0.6f;

        /// <summary>
        /// Draws one line, cut with "..." to fit <paramref name="maxWidth"/> (normalized; 0 = to the
        /// window's right edge). Widths are the White font's real ones (HeimdallPanelText).
        /// </summary>
        private void Label(string text, float x, float y, float scale, Color color, bool centered = false, float maxWidth = 0f)
        {
            scale = Math.Max(scale, MinScale);
            if (Covered(x, y + scale * HeimdallPanelText.LineHeight))
            {
                return;
            }

            if (!centered)
            {
                var room = Left + Width - 0.006f - x;
                if (maxWidth <= 0f || maxWidth > room)
                {
                    maxWidth = room;
                }
            }

            text = maxWidth > 0f ? HeimdallPanelText.Fit(text, scale, maxWidth) : text ?? string.Empty;
            MyScreenSpaceText.Draw(_font, text, new Vector2(x, y), scale, color,
                centered ? MyGuiDrawAlignEnum.HORISONTAL_CENTER_AND_VERTICAL_TOP : MyGuiDrawAlignEnum.HORISONTAL_LEFT_AND_VERTICAL_TOP, 1f, MyScreenSpaceLayer.AboveHud);
        }

        private static string Value(Dictionary<string, string> meta, string key)
        {
            string value;
            return meta.TryGetValue(key, out value) && value.Length > 0 ? value : "-";
        }

        private static string Distance(string metres)
        {
            double value;
            if (!double.TryParse(metres, System.Globalization.NumberStyles.Float, System.Globalization.CultureInfo.InvariantCulture, out value) || value < 0)
            {
                return "-";
            }

            return value >= 1000 ? (value / 1000).ToString("0.0", System.Globalization.CultureInfo.InvariantCulture) + " km" : ((int)value) + " m";
        }

        private static string Seconds(string seconds)
        {
            int value;
            if (!int.TryParse(seconds, out value) || value < 0)
            {
                return "-";
            }

            return value >= 60 && value % 60 == 0 ? (value / 60) + " min" : value + " s";
        }

        /// <summary>Word-wrapped lines of a text by characters, at most <paramref name="maxLines"/> (the last one clipped). Layout uses HeimdallPanelText.Wrap.</summary>
        public static List<string> Wrap(string text, int width, int maxLines)
        {
            var lines = new List<string>();
            foreach (var paragraph in (text ?? string.Empty).Replace("\r", string.Empty).Split('\n'))
            {
                var line = string.Empty;
                foreach (var word in paragraph.Split(' '))
                {
                    if (line.Length > 0 && line.Length + 1 + word.Length > width)
                    {
                        lines.Add(line);
                        line = string.Empty;
                    }

                    line = line.Length == 0 ? word : line + " " + word;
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
                lines[maxLines - 1] = Clip(lines[maxLines - 1] + " ...", width);
            }

            for (var i = 0; i < lines.Count; i++)
            {
                lines[i] = Clip(lines[i], width);
            }

            return lines;
        }

        private static string Clip(string text, int max)
        {
            text = text ?? string.Empty;
            return text.Length <= max ? text : text.Substring(0, max - 1) + "...";
        }
    }
}

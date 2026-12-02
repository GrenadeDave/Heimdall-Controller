using System;
using System.Collections.Generic;
using Sandbox.ModAPI;
using VRage.Input;
using VRageMath;

namespace HeimdallClient
{
    /// <summary>
    /// L7-13: staff tools on the Admin page and the Commands page (the panel's
    /// !help), drawn from what the server says the rank may run (staff.caps,
    /// L5-19's caps slot). A tool opens a small form: presets, pickers and,
    /// where needed, a typed one-line field. Destructive commands ask first.
    /// Every run is checked again on the server and written to the audit log.
    /// </summary>
    public partial class HeimdallPanelScreen
    {
        /// <summary>
        /// L7-13 spike: typed text in the panel (IMyInput.TextInput). If the owner's
        /// client test finds it unreliable this goes false: presets stay, "Search all
        /// items" is hidden, and anything that must be typed shows the chat line instead.
        /// </summary>
        private static readonly bool TypingWorks = true;

        private const float ToolWidth = 0.105f;
        private const float ToolGap = 0.006f;
        private const int ItemsPerPage = 12;

        private PanelResponse _capsResponse;
        private StaffCaps _caps = new StaffCaps();
        private bool _capsAsked;
        private DateTime _capsRefreshUtc = DateTime.MaxValue;
        /// <summary>The player whose tools are shown (Steam ID), or null for the player list.</summary>
        private string _toolsSteam;
        private string _toolsName = string.Empty;
        private StaffCommand _form;
        private readonly Dictionary<string, string> _formValues = new Dictionary<string, string>();
        private readonly Dictionary<string, PanelTextField> _fields = new Dictionary<string, PanelTextField>();
        /// <summary>The field being typed in (an argument name, or ItemSearch), or null.</summary>
        private string _focus;
        private const string ItemSearch = "#items";
        private PanelResponse _itemResults;
        private bool _itemSearchOpen;
        private int _itemPage;
        private string _badArg;
        private readonly KeyRepeat _backspace = new KeyRepeat();

        // ---- answers ----------------------------------------------------

        /// <summary>A staff answer; true when it was handled here.</summary>
        private bool DeliverStaff(PanelResponse response)
        {
            var ok = response.Status == HeimdallPanelMessage.StatusOk;
            switch (response.Op)
            {
                case HeimdallPanelMessage.OpStaffCaps:
                    _capsResponse = response;
                    _caps = StaffCaps.Read(response);
                    if (_caps.Ready)
                    {
                        // The Controller's answer decides who sees the Admin page, never a rank's name.
                        _staff = _caps.Staff;
                    }

                    _capsRefreshUtc = _caps.State == "loading" ? DateTime.UtcNow.AddSeconds(3) : DateTime.MaxValue;
                    if (!ok && _page == PageCommands)
                    {
                        _pageErrors[response.Op] = response.Text.Length > 0 ? response.Text : Plain(response.Status);
                    }
                    else
                    {
                        _pageErrors.Remove(response.Op);
                    }

                    if (_form != null && _caps.Ready && _caps.Find(_form.Name) == null)
                    {
                        // The rank changed under the open form: it can no longer run this.
                        CloseForm();
                        SetStatus("Your rank can no longer use that tool.", Warn);
                    }

                    return true;
                case HeimdallPanelMessage.OpStaffItems:
                    _itemResults = response;
                    _itemPage = 0;
                    if (!ok || response.Rows == 0)
                    {
                        SetStatus(response.Text.Length > 0 ? response.Text : Plain(response.Status), Warn);
                    }

                    return true;
                case HeimdallPanelMessage.OpStaffRun:
                    StaffRunAnswer(response, ok);
                    return true;
                default:
                    return false;
            }
        }

        private void StaffRunAnswer(PanelResponse response, bool ok)
        {
            var meta = HeimdallPanelMessage.ParseMeta(response.Meta);
            string reason, arg, seconds;
            meta.TryGetValue("reason", out reason);
            meta.TryGetValue("arg", out arg);
            var text = response.Text;
            if (text.Length == 0)
            {
                text = ok ? "Done." : StaffView.Refusal(reason, arg) ?? Plain(response.Status);
            }

            if (response.Status == "cooldown" && meta.TryGetValue("cooldownSeconds", out seconds) && seconds.Length > 0 && response.Text.Length == 0)
            {
                text = "On cooldown: try again in " + seconds + " s.";
            }

            // The server dropped this rank's cached list after the run: read it again.
            _capsRefreshUtc = DateTime.UtcNow.AddSeconds(1);
            if (ok)
            {
                CloseForm();
                SetStatus(text, Good);
                if (_page == PageAdmin)
                {
                    _session.Send(HeimdallPanelMessage.OpAdminPlayers, new string[0]);
                }

                return;
            }

            if (reason == "invalid-arg" && !string.IsNullOrEmpty(arg))
            {
                _badArg = arg;
                if (_fields.ContainsKey(arg))
                {
                    _focus = arg;
                }
            }
            else if (reason == "player-not-here")
            {
                _session.Send(HeimdallPanelMessage.OpAdminPlayers, new string[0]);
            }

            SetStatus(text, response.Status == "denied" ? Bad : Warn);
        }

        /// <summary>Ask for the rank's list once per panel, again when it was loading, and after each run.</summary>
        private void RefreshCaps()
        {
            if (!_capsAsked || DateTime.UtcNow >= _capsRefreshUtc && !_session.Waiting(HeimdallPanelMessage.OpStaffCaps))
            {
                if (_session.Send(HeimdallPanelMessage.OpStaffCaps, new string[0]))
                {
                    _capsAsked = true;
                    _capsRefreshUtc = DateTime.MaxValue;
                }
            }
        }

        // ---- clicks ------------------------------------------------------

        /// <summary>A staff button; true when it was handled here.</summary>
        private bool StaffClick(Button button)
        {
            switch (button.Op)
            {
                case "staff-tools":
                    _toolsSteam = button.Arg;
                    _toolsName = button.Name ?? string.Empty;
                    _scroll = 0;
                    CloseForm();
                    return true;
                case "staff-back":
                    if (_form != null)
                    {
                        CloseForm();
                    }
                    else
                    {
                        _toolsSteam = null;
                        // A grids list fetched for a grid form is not a page of its own.
                        _adminGrids = null;
                    }

                    _scroll = 0;
                    return true;
                case "staff-open":
                    OpenForm(_caps.Find(button.Arg));
                    return true;
                case "staff-set":
                    if (_form != null)
                    {
                        SetValue(button.Arg, button.Arg2);
                    }

                    return true;
                case "staff-focus":
                    _focus = button.Arg;
                    return true;
                case "staff-search":
                    _itemSearchOpen = !_itemSearchOpen;
                    _focus = _itemSearchOpen ? ItemSearch : null;
                    if (_itemSearchOpen && !_fields.ContainsKey(ItemSearch))
                    {
                        _fields[ItemSearch] = new PanelTextField(StaffView.MaxItemQuery, false);
                    }

                    return true;
                case "staff-find":
                    SearchItems();
                    return true;
                case "staff-page":
                    _itemPage = Math.Max(0, _itemPage + (button.Arg == "next" ? 1 : -1));
                    return true;
                case "staff-run":
                    RunForm(false);
                    return true;
                case "staff-send":
                    // The confirm box said yes.
                    RunForm(true);
                    return true;
                case HeimdallPanelMessage.OpAdminGoto:
                    return StaffGoto(button);
                default:
                    return false;
            }
        }

        /// <summary>
        /// L9-14 #6: Teleport goes through the staff run when the server offers ext.panel.goto there.
        /// That path carries the player as the target, so the server's target protection applies:
        /// a moderator can't teleport to an admin. Without it (an older server), the old request.
        /// </summary>
        private bool StaffGoto(Button button)
        {
            var teleport = _caps.Ready ? _caps.Find("ext.panel.goto") : null;
            var player = teleport != null && teleport.Runnable ? StaffView.PlayerArg(teleport) : null;
            if (player == null || string.IsNullOrEmpty(button.Arg))
            {
                return false;
            }

            if (!_session.Send(HeimdallPanelMessage.OpStaffRun, new[] { teleport.Name, "1", player.Name, button.Arg }))
            {
                SetStatus("Still waiting for the server...", Muted);
                return true;
            }

            SetStatus("Teleporting...", Muted);
            return true;
        }

        private void OpenForm(StaffCommand command)
        {
            CloseForm();
            if (command == null || !command.Runnable)
            {
                SetStatus("Your rank can't use that tool now.", Warn);
                return;
            }

            _form = command;
            foreach (var arg in command.Args)
            {
                if (StaffView.Typed(arg.Kind))
                {
                    _fields[arg.Name] = new PanelTextField(StaffView.Numeric(arg.Kind) ? 20 : arg.MaxChars, StaffView.Numeric(arg.Kind));
                }
            }

            var player = StaffView.PlayerArg(command);
            if (player != null && _toolsSteam != null)
            {
                SetValue(player.Name, _toolsSteam);
            }

            foreach (var arg in command.Args)
            {
                if (arg.Kind == "entity" && _toolsSteam != null && !(_adminGrids != null && Meta(_adminGrids, "steamId") == _toolsSteam))
                {
                    // Grid pickers: this player's grids, as the Grids button lists them.
                    _session.Send(HeimdallPanelMessage.OpAdminGrids, new[] { _toolsSteam });
                    break;
                }
            }

            if (command.Args.Count == 0 && !command.Confirm)
            {
                SetStatus(command.Usage, Muted);
            }

            foreach (var arg in command.Args)
            {
                if (_fields.ContainsKey(arg.Name) && arg != player)
                {
                    // The first field to type in has the caret; presets can still be clicked.
                    _focus = TypingWorks ? arg.Name : null;
                    break;
                }
            }
        }

        private void CloseForm()
        {
            _form = null;
            _formValues.Clear();
            _fields.Clear();
            _focus = null;
            _itemResults = null;
            _itemSearchOpen = false;
            _itemPage = 0;
            _badArg = null;
            _confirm = null;
        }

        private void SetValue(string name, string value)
        {
            _formValues[name] = value ?? string.Empty;
            PanelTextField field;
            if (_fields.TryGetValue(name, out field))
            {
                field.Set(value);
            }

            if (_badArg == name)
            {
                _badArg = null;
            }
        }

        private void SearchItems()
        {
            PanelTextField field;
            var query = _fields.TryGetValue(ItemSearch, out field) ? field.Value.Trim() : string.Empty;
            if (query.Length < 2)
            {
                SetStatus("Type at least 2 letters to search.", Warn);
                return;
            }

            if (_session.Send(HeimdallPanelMessage.OpStaffItems, new[] { query }))
            {
                SetStatus("Searching...", Muted);
            }
        }

        private void RunForm(bool confirmed)
        {
            if (_form == null)
            {
                return;
            }

            var missing = StaffView.Missing(_form, _formValues);
            if (missing != null)
            {
                SetStatus(missing, Warn);
                return;
            }

            if (_form.Confirm && !confirmed)
            {
                _confirm = new Button { Op = "staff-send" };
                _confirmText = StaffView.Question(_form, _formValues, _toolsName, GridNames());
                return;
            }

            if (!_session.Send(HeimdallPanelMessage.OpStaffRun, StaffView.RunArgs(_form, _formValues, confirmed)))
            {
                SetStatus("Still waiting for the server...", Muted);
                return;
            }

            SetStatus("Running " + StaffView.ButtonText(_form).ToLowerInvariant() + "...", Muted);
        }

        /// <summary>The picked player's grid names by ID, for the confirm question.</summary>
        private Dictionary<string, string> GridNames()
        {
            var names = new Dictionary<string, string>();
            if (_adminGrids != null && Meta(_adminGrids, "steamId") == _toolsSteam)
            {
                for (var row = 0; row < _adminGrids.Rows; row++)
                {
                    names[_adminGrids.Cell(row, 0)] = _adminGrids.Cell(row, 1);
                }
            }

            return names;
        }

        // ---- keys ------------------------------------------------------------

        /// <summary>Typing in a focused field takes the keyboard; true when this frame's keys were used here.</summary>
        private bool StaffInput(VRage.ModAPI.IMyInput input)
        {
            if (_form == null || _page != PageAdmin || _confirm != null)
            {
                return false;
            }

            PanelTextField field;
            if (_focus == null || !_fields.TryGetValue(_focus, out field))
            {
                if (input.IsNewKeyPressed(MyKeys.Enter))
                {
                    RunForm(false);
                    return true;
                }

                return false;
            }

            if (TypingWorks)
            {
                field.Feed(input.TextInput);
                if (_backspace.Step(input.IsKeyPress(MyKeys.Back), (long)(DateTime.UtcNow - DateTime.MinValue).TotalMilliseconds))
                {
                    field.Backspace();
                }

                if (_focus != ItemSearch)
                {
                    _formValues[_focus] = field.Value;
                }

                if (field.Refused)
                {
                    SetStatus(field.Digits ? "Only digits here." : "Quotes and backslashes can't be used, and the field has a limit.", Warn);
                }
            }

            if (input.IsNewKeyPressed(MyKeys.Enter))
            {
                if (_focus == ItemSearch)
                {
                    SearchItems();
                }
                else
                {
                    RunForm(false);
                }
            }
            else if (input.IsNewKeyPressed(MyKeys.Tab))
            {
                NextField(input.IsAnyShiftKeyPressed() ? -1 : 1);
            }

            // Arrows, Page keys and Tab's page change stay off while typing.
            return true;
        }

        private void NextField(int step)
        {
            var names = new List<string>();
            foreach (var arg in _form.Args)
            {
                if (_fields.ContainsKey(arg.Name) && arg != StaffView.PlayerArg(_form))
                {
                    names.Add(arg.Name);
                }
            }

            if (_itemSearchOpen)
            {
                names.Add(ItemSearch);
            }

            if (names.Count == 0)
            {
                return;
            }

            var at = names.IndexOf(_focus);
            _focus = names[((at < 0 ? 0 : at + step) % names.Count + names.Count) % names.Count];
        }

        /// <summary>Esc: leave the field, then the form, then the player's tools. True when it was used here.</summary>
        private bool StaffCancel()
        {
            if (_page != PageAdmin)
            {
                return false;
            }

            if (_confirm != null && _confirm.Op == "staff-send")
            {
                _confirm = null;
                SetStatus("Nothing was changed.", Muted);
                return true;
            }

            if (_focus != null)
            {
                _focus = null;
                return true;
            }

            if (_form != null)
            {
                CloseForm();
                return true;
            }

            if (_toolsSteam != null)
            {
                _toolsSteam = null;
                return true;
            }

            return false;
        }

        // ---- drawing: Admin ----------------------------------------------------

        /// <summary>The tools that need no player (say, save, plugin commands), above the player list.</summary>
        private float DrawServerTools(float x, float y, float width)
        {
            if (!_caps.Ready)
            {
                return y;
            }

            var bx = x;
            var any = false;
            foreach (var group in StaffView.Groups)
            {
                foreach (var command in _caps.Tools(group, false))
                {
                    if (!any)
                    {
                        Label("SERVER TOOLS", x, y + 0.008f, 0.55f, Muted);
                        bx = x + 0.1f;
                        any = true;
                    }

                    if (bx + ToolWidth > x + width)
                    {
                        break;
                    }

                    AddButton(StaffView.ButtonText(command), bx, y, ToolWidth, 0.03f, "staff-open", command.Name, false);
                    bx += ToolWidth + ToolGap;
                }
            }

            return any ? y + 0.04f : y;
        }

        /// <summary>True when the rank has tools for a picked player (the rows get a Tools button).</summary>
        private bool HasPlayerTools()
        {
            if (!_caps.Ready)
            {
                return false;
            }

            foreach (var group in StaffView.Groups)
            {
                if (_caps.Tools(group, true).Count > 0)
                {
                    return true;
                }
            }

            return false;
        }

        private void DrawStaffTools(float x, float y, float width)
        {
            AddButton("< Back", x, y - 0.004f, 0.08f, 0.03f, "staff-back", null, false);
            Label("Tools for " + _toolsName, x + 0.1f, y, 0.8f, TextColor, false, width - 0.1f);
            y += 0.045f;
            Label("Your rank's tools for this player. Each one is checked again and written to the audit log.", x, y, 0.58f, Muted, false, width);
            y += 0.04f;
            var any = false;
            foreach (var group in StaffView.Groups)
            {
                var tools = _caps.Tools(group, true);
                if (tools.Count == 0)
                {
                    continue;
                }

                any = true;
                Label(group.ToUpperInvariant(), x, y, 0.55f, Muted);
                y += 0.026f;
                var bx = x;
                foreach (var command in tools)
                {
                    if (bx + ToolWidth > x + width)
                    {
                        bx = x;
                        y += 0.038f;
                    }

                    AddButton(StaffView.ButtonText(command), bx, y, ToolWidth, 0.032f, "staff-open", command.Name, false);
                    bx += ToolWidth + ToolGap;
                }

                y += 0.05f;
            }

            if (!any)
            {
                Label(_caps.Ready ? "Your rank has no tools for players." : "Loading your rank's tools...", x, y, 0.66f, Muted);
            }
        }

        private void DrawStaffForm(float x, float y, float width)
        {
            var command = _form;
            AddButton("< Back", x, y - 0.004f, 0.08f, 0.03f, "staff-back", null, false);
            var player = StaffView.PlayerArg(command);
            var title = StaffView.ButtonText(command) + (StaffView.ForPlayer(command) && _toolsName.Length > 0 ? (player != null ? " " : " of ") + _toolsName : string.Empty);
            Label(title, x + 0.1f, y, 0.8f, TextColor, false, width - 0.1f);
            y += 0.04f;
            Label(command.Title.Length > 0 ? command.Title : command.Usage, x, y, 0.6f, Muted, false, width);
            y += 0.036f;
            var needsChat = false;
            foreach (var arg in command.Args)
            {
                if (arg == player)
                {
                    continue;
                }

                Label(arg.Label.ToUpperInvariant() + (arg.Required ? "" : "  (optional)"), x, y, 0.55f, _badArg == arg.Name ? Bad : Muted);
                y += 0.024f;
                y = DrawArg(arg, x, y, width, ref needsChat);
                y += 0.012f;
            }

            if (command.Args.Count == 0 || player != null && command.Args.Count == 1)
            {
                Label("Nothing to fill in.", x, y, 0.62f, Muted);
                y += 0.03f;
            }

            if (needsChat)
            {
                Label("Typing isn't available in the panel. In chat: " + StaffView.ChatHint(command, _formValues), x, y, 0.6f, Warn, false, width);
            }

            var bottom = Top + Height - 0.095f;
            Label(_focus != null ? "Enter: " + StaffView.ButtonText(command) + "   Tab: next field   Esc: leave the field" : "Enter: " + StaffView.ButtonText(command) + "   Esc: back",
                x, bottom + 0.008f, 0.58f, Muted, false, width - 0.27f);
            AddButton("Cancel", x + width - 0.25f, bottom, 0.1f, 0.034f, "staff-back", null, false);
            AddButton(StaffView.ButtonText(command), x + width - 0.14f, bottom, 0.14f, 0.034f, "staff-run", null, true);
        }

        private float DrawArg(StaffArg arg, float x, float y, float width, ref bool needsChat)
        {
            string value;
            _formValues.TryGetValue(arg.Name, out value);
            value = value ?? string.Empty;
            var presets = new List<StaffPreset>();
            switch (arg.Kind)
            {
                case "minutes":
                    presets = StaffView.MinutesPresets(arg);
                    break;
                case "amount":
                    presets = StaffView.AmountPresets(arg);
                    break;
                case "reason":
                    foreach (var reason in StaffView.Reasons)
                    {
                        if (reason.Length <= arg.MaxChars)
                        {
                            presets.Add(new StaffPreset(reason, reason));
                        }
                    }

                    break;
                case "rank":
                    foreach (var rank in arg.Choices.Count > 0 ? arg.Choices : _caps.Ranks)
                    {
                        presets.Add(new StaffPreset(StaffView.Words(rank), rank));
                    }

                    break;
                case "choice":
                    foreach (var choice in arg.Choices)
                    {
                        presets.Add(new StaffPreset(StaffView.ChoiceText(arg, choice), choice));
                    }

                    break;
                case "item":
                    return DrawItems(arg, value, x, y, width);
                case "entity":
                    if (_adminGrids != null && Meta(_adminGrids, "steamId") == _toolsSteam)
                    {
                        for (var row = 0; row < _adminGrids.Rows && presets.Count < 12; row++)
                        {
                            presets.Add(new StaffPreset(_adminGrids.Cell(row, 1), _adminGrids.Cell(row, 0)));
                        }
                    }

                    break;
            }

            y = Presets(arg.Name, presets, value, x, y, width);
            if (_fields.ContainsKey(arg.Name))
            {
                if (TypingWorks)
                {
                    y = Field(arg.Name, x, y, Math.Min(width, StaffView.Numeric(arg.Kind) ? 0.22f : width));
                }
                else if (presets.Count == 0 && value.Length == 0 && arg.Required)
                {
                    needsChat = true;
                }
            }

            return y;
        }

        /// <summary>Preset buttons; the chosen one is highlighted. Returns the next free line.</summary>
        private float Presets(string name, List<StaffPreset> presets, string value, float x, float y, float width)
        {
            if (presets.Count == 0)
            {
                return y;
            }

            var bx = x;
            foreach (var preset in presets)
            {
                if (bx + ToolWidth > x + width)
                {
                    bx = x;
                    y += 0.036f;
                }

                AddButton(preset.Label, bx, y, ToolWidth, 0.03f, "staff-set", name, preset.Value == value).Arg2 = preset.Value;
                bx += ToolWidth + ToolGap;
            }

            return y + 0.038f;
        }

        /// <summary>The owner's item list (no typing), a page at a time, and "Search all items" when typing works.</summary>
        private float DrawItems(StaffArg arg, string value, float x, float y, float width)
        {
            var ids = new List<string>();
            var names = new List<string>();
            if (_itemSearchOpen && _itemResults != null && _itemResults.Status == HeimdallPanelMessage.StatusOk)
            {
                for (var row = 0; row < _itemResults.Rows; row++)
                {
                    ids.Add(_itemResults.Cell(row, 0));
                    names.Add(_itemResults.Cell(row, 1).Length > 0 ? _itemResults.Cell(row, 1) : StaffView.ItemLabel(_itemResults.Cell(row, 0)));
                }
            }
            else
            {
                foreach (var id in arg.Choices)
                {
                    ids.Add(id);
                    names.Add(StaffView.ItemLabel(id));
                }
            }

            for (var i = 0; i < names.Count; i++)
            {
                // Two results with one name (a search's "Platinum" ingot and ore): add the type.
                if (names.IndexOf(names[i]) != i || names.LastIndexOf(names[i]) != i)
                {
                    var slash = ids[i].IndexOf('/');
                    names[i] = names[i] + (slash > 0 ? " (" + ids[i].Substring(0, slash) + ")" : string.Empty);
                }
            }

            var pages = Math.Max(1, (ids.Count + ItemsPerPage - 1) / ItemsPerPage);
            _itemPage = Math.Min(_itemPage, pages - 1);
            var presets = new List<StaffPreset>();
            for (var i = _itemPage * ItemsPerPage; i < ids.Count && i < (_itemPage + 1) * ItemsPerPage; i++)
            {
                presets.Add(new StaffPreset(names[i], ids[i]));
            }

            if (presets.Count == 0)
            {
                Label(_itemSearchOpen ? "Type a name and press Enter." : "The server lists no items to give.", x, y, 0.6f, Muted);
                y += 0.03f;
            }

            y = Presets(arg.Name, presets, value, x, y, width);
            var bx = x;
            if (pages > 1)
            {
                AddButton("< Prev", bx, y, 0.07f, 0.028f, "staff-page", "prev", false);
                Label((_itemPage + 1) + " / " + pages, bx + 0.078f, y + 0.005f, 0.6f, Muted);
                AddButton("Next >", bx + 0.13f, y, 0.07f, 0.028f, "staff-page", "next", false);
                bx += 0.21f;
            }

            if (TypingWorks)
            {
                AddButton(_itemSearchOpen ? "Owner's list" : "Search all items", bx, y, 0.13f, 0.028f, "staff-search", null, false);
                if (_itemSearchOpen)
                {
                    Field(ItemSearch, bx + 0.14f, y - 0.002f, Math.Min(0.22f, x + width - bx - 0.22f));
                    AddButton("Find", Math.Min(x + width - 0.07f, bx + 0.37f), y, 0.07f, 0.028f, "staff-find", null, false);
                }
            }

            if (value.Length > 0)
            {
                Label("Chosen: " + StaffView.ItemLabel(value), x, y + 0.036f, 0.6f, Accent, false, width);
                y += 0.03f;
            }

            return y + 0.04f;
        }

        /// <summary>A one-line field; a click puts the caret in it. Returns the next free line.</summary>
        private float Field(string name, float x, float y, float width)
        {
            PanelTextField field;
            if (!_fields.TryGetValue(name, out field))
            {
                return y;
            }

            var focused = _focus == name;
            Rect(x, y, width, 0.03f, focused ? SurfaceHover : Surface);
            Outline(x, y, width, 0.03f, _badArg == name ? Bad : focused ? Accent : Border);
            var caret = focused && DateTime.UtcNow.Millisecond < 600;
            var chars = Math.Max(4, (int)(width / 0.0072f));
            var text = field.Value.Length == 0 && !focused ? (field.Digits ? "Click to type a number" : "Click to type") : field.Display(caret, chars);
            Label(text, x + 0.005f, y + 0.006f, 0.62f, field.Value.Length == 0 && !focused ? Muted : TextColor, false, width - 0.01f);
            _buttons.Add(new Button { Min = new Vector2(x, y), Max = new Vector2(x + width, y + 0.03f), Op = "staff-focus", Arg = name });
            return y + 0.036f;
        }

        // ---- drawing: Commands page --------------------------------------------

        private void DrawCommands(float x, float y, float width)
        {
            Heading("Commands", x, y, width, HeimdallPanelMessage.OpStaffCaps);
            y += 0.04f;
            var rank = _caps.Rank.Length > 0 ? " (" + StaffView.Words(_caps.Rank) + ")" : string.Empty;
            Label("The commands your rank" + rank + " can use. Type them in chat; staff tools are also on the Admin page.", x, y, 0.58f, Muted, false, width);
            y += 0.036f;
            if (!_caps.Ready)
            {
                if (_capsResponse != null && _caps.State == "loading")
                {
                    Label("Loading...", x, y + 0.01f, 0.7f, Muted);
                }

                return;
            }

            // One flat list of group headings and commands, scrolled like the other pages.
            var lines = new List<KeyValuePair<string, StaffCommand>>();
            var order = new List<string> { StaffView.Everyone };
            order.AddRange(StaffView.Groups);
            order.Add(StaffView.Panel);
            foreach (var group in order)
            {
                var first = true;
                foreach (var command in _caps.Commands)
                {
                    if (command.Group != group)
                    {
                        continue;
                    }

                    if (first)
                    {
                        lines.Add(new KeyValuePair<string, StaffCommand>(group == StaffView.Panel ? "Panel (Admin page)" : group, null));
                        first = false;
                    }

                    lines.Add(new KeyValuePair<string, StaffCommand>(null, command));
                }
            }

            if (lines.Count == 0)
            {
                Label("Your rank has no commands on this server.", x, y + 0.01f, 0.7f, Muted);
                return;
            }

            _scrollRows = lines.Count;
            var visible = 15;
            _scrollVisible = visible;
            for (var i = _scroll; i < lines.Count && i < _scroll + visible; i++)
            {
                var line = lines[i];
                if (line.Value == null)
                {
                    Label(line.Key.ToUpperInvariant(), x, y + 0.008f, 0.55f, Muted);
                    y += 0.03f;
                    continue;
                }

                Rect(x, y, width, CompactRow - 0.003f, (i & 1) == 0 ? Surface : Back);
                var usage = line.Value.Usage.Length > 0 ? line.Value.Usage : "!" + line.Value.Name.Replace('.', ' ');
                Label(usage, x + 0.006f, y + 0.004f, 0.6f, Accent, false, width * 0.42f - 0.012f);
                Label(line.Value.Title, x + width * 0.42f, y + 0.004f, 0.6f, TextColor, false, width * 0.58f - 0.006f);
                y += CompactRow;
            }

            MoreRows(lines.Count, visible, x, y);
        }
    }
}

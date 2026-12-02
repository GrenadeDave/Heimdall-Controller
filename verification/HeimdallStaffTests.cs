using System;
using System.Collections.Generic;
using System.Globalization;
using Heimdall.Native.Commands;
using Heimdall.Sdk;
using Heimdall.Sdk.Wire;

/// <summary>
/// Offline proof for L5-19 (COMMANDS.md section 24): the staff tools' forms,
/// every refusal, confirm, the plain-words answers, the item index, the caps
/// cache and snapshot, the SDK's declared forms, the broker's staff path and,
/// with --controller, the real capabilities route.
/// </summary>
internal static partial class CommandsTests
{
    private const string StaffAda = "76561198000000011";
    private const string StaffBob = "76561198000000012";

    private static Dictionary<string, object> Values(params object[] pairs)
    {
        var values = new Dictionary<string, object>(StringComparer.Ordinal);
        for (var i = 0; i + 1 < pairs.Length; i += 2)
        {
            values[(string)pairs[i]] = pairs[i + 1];
        }

        return values;
    }

    private static string Words(StaffPlan plan)
    {
        return plan.Refused ? "refused:" + plan.Refusal + ":" + plan.Arg : string.Join("|", plan.Arguments);
    }

    private static void StaffChecks()
    {
        // ---- the table ----
        var names = new List<string>(StaffForms.BuiltinNames);
        names.Sort(StringComparer.Ordinal);
        Check("staff-table-commands", string.Join(",", names.ToArray()) ==
                                      "ban,demote,give,grids.delete,grids.list,grids.stop,kick,mute,promote,save,say,tp,unban,unmute",
            string.Join(",", names.ToArray()));
        var confirm = new List<string>();
        foreach (var name in names)
        {
            if (StaffForms.Builtin(name).Confirm)
            {
                confirm.Add(name);
            }
        }

        Check("staff-table-confirm", string.Join(",", confirm.ToArray()) == "ban,demote,give,grids.delete,kick,promote", string.Join(",", confirm.ToArray()));
        var ownPage = true;
        foreach (var name in StaffForms.OwnPage)
        {
            ownPage &= StaffForms.Builtin(name) == null && CommandCatalog.Find(name) != null;
        }

        Check("staff-own-pages-not-runnable", ownPage && StaffForms.Builtin("tp") != null);
        foreach (var name in names)
        {
            // Every built-in form's command exists in chat's catalogue.
            Check("staff-form-in-catalogue-" + name, CommandCatalog.Find(name) != null);
        }

        // ---- refusals ----
        Func<string, bool> items = id => id == "Component/SteelPlate" || id == "Ore/Ice";
        Check("staff-not-runnable", StaffForms.Plan(null, null, true, items).Refusal == "not-runnable");
        var kick = StaffForms.Builtin("kick");
        Check("staff-confirm-required", StaffForms.Plan(kick, Values("player", StaffAda), false, items).Refusal == "confirm-required");
        var plan = StaffForms.Plan(kick, Values("player", StaffAda, "reason", "  griefing the base "), true, items);
        Check("staff-kick-words", Words(plan) == StaffAda + "|griefing the base" && plan.Subject == StaffAda && plan.TargetSubject == null, Words(plan));
        ParsedCommand parsed;
        string error;
        var chat = InvokeBroker.ChatText("kick", plan.Arguments);
        Check("staff-kick-parses-back", CommandParser.TryParse(chat, out parsed, out error) && parsed.Name == "kick" &&
                                        string.Join("|", parsed.Args) == Words(plan), chat + " " + error);
        foreach (var bad in new[] { "say \"hi\"", "back\\slash", "line\nbreak", "tab\tbad", new string('x', 201) })
        {
            var refused = StaffForms.Plan(kick, Values("player", StaffAda, "reason", bad), true, items);
            Check("staff-text-refused-" + bad.Length, refused.Refusal == "invalid-arg" && refused.Arg == "reason", Words(refused));
        }

        Check("staff-text-200-ok", !StaffForms.Plan(kick, Values("player", StaffAda, "reason", new string('x', 200)), true, items).Refused);
        Check("staff-unknown-field", StaffForms.Plan(kick, Values("player", StaffAda, "extra", "x"), true, items).Arg == "extra");
        Check("staff-required-missing", StaffForms.Plan(kick, Values("reason", "x"), true, items).Arg == "player");
        Check("staff-player-not-steam-id", StaffForms.Plan(kick, Values("player", "Bob"), true, items).Arg == "player" &&
                                            StaffForms.Plan(kick, Values("player", "0765"), true, items).Arg == "player");
        Check("staff-player-number-ok", Words(StaffForms.Plan(kick, Values("player", 76561198000000011UL), true, items)) == StaffAda);

        // ---- mute ----
        var mute = StaffForms.Builtin("mute");
        Check("staff-mute-minutes", Words(StaffForms.Plan(mute, Values("player", StaffAda, "minutes", "30", "reason", "spam"), false, items)) ==
                                    StaffAda + "|30|spam");
        Check("staff-mute-minutes-bounds", StaffForms.Plan(mute, Values("player", StaffAda, "minutes", 0), false, items).Arg == "minutes" &&
                                           StaffForms.Plan(mute, Values("player", StaffAda, "minutes", 43201), false, items).Arg == "minutes" &&
                                           !StaffForms.Plan(mute, Values("player", StaffAda, "minutes", 43200L), false, items).Refused &&
                                           StaffForms.Plan(mute, Values("player", StaffAda, "minutes", 2.5), false, items).Arg == "minutes");
        Check("staff-mute-no-minutes-reason", Words(StaffForms.Plan(mute, Values("player", StaffAda, "reason", "spam"), false, items)) == StaffAda + "|spam");
        Check("staff-mute-number-reason-refused", StaffForms.Plan(mute, Values("player", StaffAda, "reason", "42 spam"), false, items).Arg == "reason");

        // ---- tp, give, grids, ranks ----
        var tp = StaffForms.Builtin("tp");
        Check("staff-tp-modes", Words(StaffForms.Plan(tp, Values("player", StaffAda, "mode", "to"), false, items)) == StaffAda &&
                                Words(StaffForms.Plan(tp, Values("player", StaffAda), false, items)) == StaffAda &&
                                Words(StaffForms.Plan(tp, Values("player", StaffAda, "mode", "here"), false, items)) == StaffAda + "|here" &&
                                StaffForms.Plan(tp, Values("player", StaffAda, "mode", "there"), false, items).Arg == "mode");
        var give = StaffForms.Builtin("give");
        Check("staff-give", Words(StaffForms.Plan(give, Values("player", StaffAda, "item", "Ore/Ice", "amount", 5.0), true, items)) == StaffAda + "|Ore/Ice|5");
        Check("staff-give-unknown-item", StaffForms.Plan(give, Values("player", StaffAda, "item", "Ore/Mithril"), true, items).Arg == "item" &&
                                         StaffForms.Plan(give, Values("player", StaffAda, "item", "Ore Ice"), true, null).Arg == "item");
        Check("staff-give-amount-bounds", StaffForms.Plan(give, Values("player", StaffAda, "item", "Ore/Ice", "amount", 0), true, items).Arg == "amount" &&
                                          StaffForms.Plan(give, Values("player", StaffAda, "item", "Ore/Ice", "amount", 1000001), true, items).Arg == "amount" &&
                                          StaffForms.Plan(give, Values("player", StaffAda, "item", "Ore/Ice", "amount", "1e3"), true, items).Arg == "amount");
        var delete = StaffForms.Builtin("grids.delete");
        Check("staff-grid-entity", Words(StaffForms.Plan(delete, Values("grid", 123456789L), true, items)) == "123456789" &&
                                   StaffForms.Plan(delete, Values("grid", "Big Ship"), true, items).Arg == "grid" &&
                                   StaffForms.Plan(delete, Values("grid", "0"), true, items).Arg == "grid");
        var promote = StaffForms.Builtin("promote");
        Check("staff-promote-rank", Words(StaffForms.Plan(promote, Values("player", StaffAda, "rank", "helper"), true, items)) == StaffAda + "|helper" &&
                                    Words(StaffForms.Plan(promote, Values("player", StaffAda), true, items)) == StaffAda &&
                                    StaffForms.Plan(promote, Values("player", StaffAda, "rank", "Bad Rank"), true, items).Arg == "rank");
        Check("staff-save-no-args", Words(StaffForms.Plan(StaffForms.Builtin("save"), null, false, items)) == string.Empty);

        // ---- plugin forms ----
        var words = StaffForms.DefaultExtension("ext.sample.hello");
        Check("staff-ext-default-words", Words(StaffForms.Plan(words, Values("words", " a b   c "), false, items)) == "a|b|c" &&
                                         Words(StaffForms.Plan(words, null, false, items)) == string.Empty && !StaffForms.TargetsPlayer(words));
        var many = new string[17];
        for (var i = 0; i < many.Length; i++)
        {
            many[i] = "w" + i;
        }

        Check("staff-ext-too-many-words", StaffForms.Plan(words, Values("words", string.Join(" ", many)), false, items).Refusal == "invalid-arg");
        var declared = StaffForms.ParseDeclared(new List<object>
        {
            Values("name", "target", "kind", "player", "label", "Player", "required", true),
            Values("name", "hours", "kind", "amount", "label", "Hours", "min", 1L, "max", 48L),
            Values("name", "note", "kind", "words", "label", "Note")
        });
        Check("staff-ext-declared-parsed", declared != null && declared.Count == 3 && declared[2].MaxChars == StaffForms.MaxTextChars);
        var form = new StaffForm { Command = "ext.sample.jail", Confirm = true };
        form.Args.AddRange(declared ?? new List<StaffArg>());
        var jail = StaffForms.Plan(form, Values("target", StaffBob, "hours", 3, "note", "cool down"), true, items);
        Check("staff-ext-target-subject", Words(jail) == StaffBob + "|3|cool|down" && jail.TargetSubject == StaffBob && StaffForms.TargetsPlayer(form), Words(jail));
        Check("staff-ext-gap-refused", StaffForms.Plan(form, Values("target", StaffBob, "note", "x"), true, items).Arg == "hours");
        Check("staff-ext-bounds", StaffForms.Plan(form, Values("target", StaffBob, "hours", 49), true, items).Arg == "hours");

        // ---- L5-20 (L9-14 #6): the server works out a plugin command's target on every path ----
        Func<string, string> online = delegate(string name) { return name == "Bob" ? StaffBob : null; }; // "Twin": two players match, so null
        string subject, why;
        Check("staff-ext-target-chat-steamid", StaffForms.ExtensionTarget(form, new[] { StaffBob, "3" }, online, out subject, out why) && subject == StaffBob, subject);
        Check("staff-ext-target-chat-name", StaffForms.ExtensionTarget(form, new[] { "Bob" }, online, out subject, out why) && subject == StaffBob, subject);
        Check("staff-ext-target-unknown-refused", !StaffForms.ExtensionTarget(form, new[] { "Nobody" }, online, out subject, out why) && subject == null &&
                                                   why == "That player isn't on this server.", why);
        Check("staff-ext-target-ambiguous-refused", !StaffForms.ExtensionTarget(form, new[] { "Twin" }, online, out subject, out why) && subject == null);
        Check("staff-ext-target-no-args", StaffForms.ExtensionTarget(form, new string[0], online, out subject, out why) && subject == null &&
                                          StaffForms.ExtensionTarget(form, null, online, out subject, out why) && subject == null);
        var bySteam = new StaffForm { Command = "ext.panel.playergrids" };
        bySteam.Args.Add(new StaffArg { Name = "steamId", Kind = "steamId", Label = "Player", Required = true });
        Check("staff-ext-target-steamid-kind", StaffForms.ExtensionTarget(bySteam, new[] { StaffAda }, online, out subject, out why) && subject == StaffAda &&
                                               !StaffForms.ExtensionTarget(bySteam, new[] { "Bob" }, online, out subject, out why) && subject == null);
        Check("staff-ext-target-none-for-words", StaffForms.ExtensionTarget(words, new[] { StaffBob }, online, out subject, out why) && subject == null &&
                                                 StaffForms.ExtensionTarget(null, new[] { StaffBob }, online, out subject, out why) && subject == null);
        Check("staff-declared-invalid",
            StaffForms.ParseDeclared(new List<object> { Values("name", "x", "kind", "laser", "label", "X") }) == null &&
            StaffForms.ParseDeclared(new List<object> { Values("name", "a", "kind", "words", "label", "A"), Values("name", "b", "kind", "text", "label", "B") }) == null &&
            StaffForms.ParseDeclared(new List<object> { Values("name", "a", "kind", "text", "label", "A"), Values("name", "a", "kind", "text", "label", "B") }) == null &&
            StaffForms.ParseDeclared(new List<object> { Values("name", "a", "kind", "amount", "label", "A", "min", 5L, "max", 1L) }) == null &&
            StaffForms.ParseDeclared(new List<object> { Values("name", "a", "kind", "choice", "label", "A") }) == null &&
            StaffForms.ParseDeclared(new List<object> { Values("name", "a", "kind", "text", "label", "A", "min", 1L) }) == null &&
            StaffForms.ParseDeclared(new List<object> { Values("name", "a", "kind", "text", "label", "A\nB") }) == null &&
            StaffForms.ParseDeclared(new List<object> { Values("name", "A", "kind", "text", "label", "A") }) == null &&
            StaffForms.ParseDeclared(new List<object>()) == null && StaffForms.ParseDeclared("x") == null);
        var nine = new List<object>();
        for (var i = 0; i < 9; i++)
        {
            nine.Add(Values("name", "a" + i, "kind", "text", "label", "A"));
        }

        Check("staff-declared-at-most-8", StaffForms.ParseDeclared(nine) == null && StaffForms.ParseDeclared(nine.GetRange(0, 8)) != null);

        // The SDK writes the form as plain values, and the host reads it back.
        var info = new CommandInfo("stafftest", "jail") { MinimumRank = HeimdallRank.Moderator, Confirm = true };
        info.Args = new List<CommandArg>
        {
            new CommandArg("target", "player", "Player") { Required = true },
            new CommandArg("hours", "amount", "Hours") { Min = 1, Max = 48 },
            new CommandArg("why", "choice", "Why") { Choices = new List<string> { "spam", "grief" } }
        };
        using (HeimdallCommands.Register(info, delegate { }))
        {
            IDictionary<string, object> definition = null;
            var list = SdkWire.SharedList<IDictionary<string, object>>(SdkWire.CommandsSlot);
            lock (list)
            {
                foreach (var entry in list)
                {
                    if (SdkWire.Text(entry, "wireName") == "ext.stafftest.jail")
                    {
                        definition = entry;
                    }
                }
            }

            var host = definition != null ? SdkHost.Parse(definition) : null;
            var hostForm = StaffForms.ExtensionForm(host);
            Check("staff-sdk-form-round-trip", hostForm != null && hostForm.Confirm && hostForm.Args.Count == 3 && hostForm.Args[1].Max == 48 &&
                                               hostForm.Args[2].Choices[1] == "grief" && StaffForms.TargetsPlayer(hostForm));
        }

        var plain = new CommandInfo("stafftest", "plain");
        using (HeimdallCommands.Register(plain, delegate { }))
        {
            IDictionary<string, object> definition = null;
            var list = SdkWire.SharedList<IDictionary<string, object>>(SdkWire.CommandsSlot);
            lock (list)
            {
                foreach (var entry in list)
                {
                    if (SdkWire.Text(entry, "wireName") == "ext.stafftest.plain")
                    {
                        definition = entry;
                    }
                }
            }

            var host = definition != null ? SdkHost.Parse(definition) : null;
            var plainForm = StaffForms.ExtensionForm(host);
            Check("staff-sdk-default-form", host != null && host.DeclaredArgs == null && !host.Confirm && plainForm.Args.Count == 1 &&
                                            plainForm.Args[0].Kind == "words" && !plainForm.Confirm);
        }

        // ---- plain words ----
        Check("staff-denied-words", StaffForms.DeniedText("target-outranks", "Bob") == "Bob's rank is equal to or above yours." &&
                                    StaffForms.DeniedText("rank-too-low", null) == "Your rank can't do that." &&
                                    StaffForms.DeniedText("denied-by-rank", "") == "Your rank can't do that." &&
                                    StaffForms.DeniedText("target-outranks", "") == "That player's rank is equal to or above yours." &&
                                    StaffForms.DeniedText("something-new", "Bob") == "Not allowed.");
        Check("staff-item-labels", StaffForms.ItemLabel("Component/SteelPlate") == "Steel Plate" && StaffForms.ItemLabel("Ore/Ice") == "Ice" &&
                                   StaffForms.ItemLabel("Component/BulletproofGlass") == "Bulletproof Glass" &&
                                   StaffForms.ItemLabel("Ammo/NATO_25x184mm") == "NATO 25x184mm", StaffForms.ItemLabel("Ammo/NATO_25x184mm"));

        // ---- the item index ----
        var index = new StaffItems();
        Check("staff-items-empty", !index.Loaded && index.Search("st").Count == 0 && index.Search(null) == null);
        var defs = new List<KeyValuePair<string, string>>
        {
            new KeyValuePair<string, string>("Component/SteelPlate", "Steel Plate"),
            new KeyValuePair<string, string>("Component/InteriorPlate", "Interior Plate"),
            new KeyValuePair<string, string>("Ingot/Stone", "Gravel"),
            new KeyValuePair<string, string>("Ore/Stone", "Stone"),
            new KeyValuePair<string, string>("Bad Id/x", "nope"),
            new KeyValuePair<string, string>("Ore/Stone", "duplicate"),
            new KeyValuePair<string, string>("Tool/Welder\"", "bad")
        };
        for (var i = 0; i < 30; i++)
        {
            defs.Add(new KeyValuePair<string, string>("ModItem/Plate" + i.ToString("00", CultureInfo.InvariantCulture), "Mod Plate " + i));
        }

        index.Load(defs);
        Check("staff-items-loaded", index.Loaded && index.Count == 34 && index.Contains("Ore/Stone") && !index.Contains("Bad Id/x") &&
                                    index.Name("Ore/Stone") == "Stone", index.Count.ToString(CultureInfo.InvariantCulture));
        var stone = index.Search("stone");
        Check("staff-items-best-first", stone.Count == 2 && (string)stone[0]["id"] == "Ore/Stone" && (string)stone[1]["id"] == "Ingot/Stone",
            stone.Count > 0 ? (string)stone[0]["id"] : "none");
        var plate = index.Search("PLATE");
        Check("staff-items-capped-and-case-free", plate.Count == StaffItems.MaxResults && (string)index.Search("steel")[0]["name"] == "Steel Plate");
        Check("staff-items-short-query", index.Search("s").Count == 0 && index.Search(" ").Count == 0 && index.Search("zz").Count == 0);

        // ---- the caps cache ----
        var book = new StaffBook();
        Dictionary<string, object> json;
        string state;
        long at;
        Check("staff-book-bad-id", !book.Read("abc", 1, out json, out state, out at) && state == "unavailable" && book.Count == 0);
        Check("staff-book-first-read-loading", book.Read(StaffAda, 1000, out json, out state, out at) && state == "loading" && json == null);
        var due = book.Due(1000);
        Check("staff-book-due-once", due.Count == 1 && due[0] == StaffAda && book.Due(1000 + StaffBook.RetryMs - 1).Count == 0 &&
                                     book.Due(1000 + StaffBook.RetryMs).Count == 1);
        book.Answered(StaffAda, null, false, 2000);
        Check("staff-book-no-answer-still-loading", !book.Read(StaffAda, 3000, out json, out state, out at) && state == "loading");
        Check("staff-book-unavailable-after-60s", !book.Read(StaffAda, 1000 + StaffBook.UnavailableMs + 1, out json, out state, out at) && state == "unavailable");
        var answer = new Dictionary<string, object>();
        answer["rank"] = "moderator";
        book.Answered(StaffAda, answer, false, 70000);
        Check("staff-book-ready", !book.Read(StaffAda, 70001, out json, out state, out at) && state == "ready" && at == 70000 && (string)json["rank"] == "moderator");
        Check("staff-book-refresh-serves-old", book.Read(StaffAda, 70000 + StaffBook.RefreshMs + 1, out json, out state, out at) && state == "ready" && json != null);
        book.Answered(StaffAda, answer, false, 120000);
        book.Invalidate(StaffAda);
        Check("staff-book-invalidate", book.Read(StaffAda, 120001, out json, out state, out at) && state == "ready");
        book.Answered(StaffAda, null, true, 121000);
        Check("staff-book-refused-unavailable", !book.Read(StaffAda, 121001, out json, out state, out at) && state == "unavailable" && json == null);
        for (var i = 0; i < StaffBook.MaxEntries + 5; i++)
        {
            book.Read("7656119900000" + i.ToString("0000", CultureInfo.InvariantCulture), 200000 + i, out json, out state, out at);
        }

        Check("staff-book-capped", book.Count == StaffBook.MaxEntries, book.Count.ToString(CultureInfo.InvariantCulture));

        // ---- the snapshot ----
        var caps = Json.Deserialize<Dictionary<string, object>>(
            "{\"schema\":\"heimdall.command-capabilities.v1\",\"rank\":\"helper\",\"base\":\"player\",\"banned\":false,\"staff\":true," +
            "\"ranks\":[\"player\",\"Bad Rank\"],\"commands\":[" +
            "{\"name\":\"help\",\"level\":\"player\",\"targetsPlayer\":false,\"reason\":\"rank-level\"}," +
            "{\"name\":\"kick\",\"level\":\"moderator\",\"targetsPlayer\":true,\"reason\":\"granted\"}," +
            "{\"name\":\"give\",\"level\":\"admin\",\"targetsPlayer\":false,\"reason\":\"granted\"}," +
            "{\"name\":\"future\",\"level\":\"admin\",\"targetsPlayer\":false,\"reason\":\"granted\"}," +
            "{\"name\":\"ext.stafftest.jail\",\"level\":\"moderator\",\"targetsPlayer\":false,\"reason\":\"granted\"}," +
            "{\"name\":\"ext.gone.away\",\"level\":\"player\",\"targetsPlayer\":false,\"reason\":\"rank-level\"}]}");
        Func<string, StaffExtension> extensions = name => name == "ext.stafftest.jail" ? new StaffExtension { Title = "Jail.", Usage = "!stafftest jail", Form = form } : null;
        var snapshot = StaffCaps.Compose(caps, "ready", 5, extensions, new List<string> { "Ore/Ice" });
        var commands = (List<IDictionary<string, object>>)snapshot["commands"];
        var byName = new Dictionary<string, IDictionary<string, object>>();
        foreach (var entry in commands)
        {
            byName[(string)entry["name"]] = entry;
        }

        Check("staff-caps-header", (string)snapshot["schema"] == "heimdall.staff.caps.v1" && (string)snapshot["state"] == "ready" &&
                                   (string)snapshot["rank"] == "helper" && (bool)snapshot["staff"] && (long)snapshot["atUnixMs"] == 5 &&
                                   string.Join(",", ((List<string>)snapshot["ranks"]).ToArray()) == "player");
        Check("staff-caps-skips-unknown", commands.Count == 4 && !byName.ContainsKey("future") && !byName.ContainsKey("ext.gone.away"));
        Check("staff-caps-help-own-page", !(bool)byName["help"]["runnable"] && !(bool)byName["help"]["staff"] && ((List<IDictionary<string, object>>)byName["help"]["args"]).Count == 0);
        var kickEntry = byName["kick"];
        Check("staff-caps-kick", (bool)kickEntry["runnable"] && (bool)kickEntry["confirm"] && (bool)kickEntry["targetsPlayer"] && (bool)kickEntry["staff"] &&
                                 (string)kickEntry["usage"] == "!kick <player> [reason]" && (string)kickEntry["title"] == "Disconnect a player." &&
                                 (string)((List<IDictionary<string, object>>)kickEntry["args"])[0]["kind"] == "player");
        var giveArgs = (List<IDictionary<string, object>>)byName["give"]["args"];
        Check("staff-caps-give-choices", (string)giveArgs[1]["kind"] == "item" && string.Join(",", ((List<string>)giveArgs[1]["choices"]).ToArray()) == "Ore/Ice" &&
                                         (long)giveArgs[2]["max"] == StaffForms.MaxGiveAmount && StaffForms.Builtin("give").Args[1].Choices == null);
        Check("staff-caps-ext", (bool)byName["ext.stafftest.jail"]["targetsPlayer"] && (bool)byName["ext.stafftest.jail"]["confirm"] &&
                                (string)byName["ext.stafftest.jail"]["title"] == "Jail.");
        var loading = StaffCaps.Compose(null, "loading", 0, extensions, null);
        Check("staff-caps-loading-empty", (string)loading["state"] == "loading" && !(bool)loading["staff"] && ((List<IDictionary<string, object>>)loading["commands"]).Count == 0);
        Check("staff-caps-unavailable-hides-stale", ((List<IDictionary<string, object>>)StaffCaps.Compose(caps, "unavailable", 5, extensions, null)["commands"]).Count == 0);

        // ---- settings ----
        var settings = CommandSettings.Parse(Json.Deserialize<Dictionary<string, object>>(
            "{\"staff\":{\"giveItems\":[\"Ore/Ice\",\"Ore/Ice\",\"Bad Item\",\"Component/SteelPlate\"]}}"));
        Check("staff-settings-give-items", string.Join(",", settings.GiveItems.ToArray()) == "Ore/Ice,Component/SteelPlate");
        var older = CommandSettings.Parse(Json.Deserialize<Dictionary<string, object>>("{\"motd\":\"x\"}"));
        Check("staff-settings-default-items", older.GiveItems.Count == 30 && older.GiveItems[0] == "Component/SteelPlate");

        // ---- the broker's staff path ----
        var broker = new InvokeBroker();
        var answers = new List<IDictionary<string, object>>();
        Action<IDictionary<string, object>> sink = delegate(IDictionary<string, object> reply) { answers.Add(reply); };
        var viaInvoke = new Dictionary<string, object> { { "actorSteamId", StaffAda }, { "command", "kick" }, { "arguments", new[] { StaffBob } }, { "origin", "panel-staff" }, { "callback", sink } };
        Check("staff-broker-invoke-cant-kick", broker.Offer(viaInvoke, 1) && answers.Count == 1 && (string)answers[0]["reason"] == "not-invokable");
        var viaStaff = new Dictionary<string, object> { { "actorSteamId", StaffAda }, { "command", "kick" }, { "arguments", new[] { StaffBob, "x" } }, { "callback", sink } };
        InvokeRequest taken;
        Check("staff-broker-staff-kick", broker.OfferStaff(viaStaff, 1) && answers.Count == 1 && broker.TryTake(out taken) &&
                                         taken.Origin == "panel-staff" && taken.Command == "kick" && taken.TargetSubject == null);
        broker.Clear();
        var ext = new Dictionary<string, object> { { "actorSteamId", StaffBob }, { "command", "ext.stafftest.jail" }, { "arguments", new[] { StaffAda, "3" } }, { "targetSubject", StaffAda }, { "callback", sink } };
        Check("staff-broker-ext-target", broker.OfferStaff(ext, 1) && broker.TryTake(out taken) && taken.TargetSubject == StaffAda);
        broker.Clear();
        var forged = new Dictionary<string, object> { { "actorSteamId", StaffBob }, { "command", "ext.stafftest.jail" }, { "targetSubject", StaffAda }, { "origin", "sdk" }, { "callback", sink } };
        Check("staff-broker-invoke-no-target", broker.Offer(forged, 1) && broker.TryTake(out taken) && taken.TargetSubject == null);
        broker.Clear();
        answers.Clear();
        var badTarget = new Dictionary<string, object> { { "actorSteamId", StaffBob }, { "command", "ext.stafftest.jail" }, { "targetSubject", "abc" }, { "callback", sink } };
        Check("staff-broker-bad-target", broker.OfferStaff(badTarget, 1) && answers.Count == 1 && (string)answers[0]["reason"] == "bad-target");
        answers.Clear();
        var help = new Dictionary<string, object> { { "actorSteamId", StaffBob }, { "command", "help" }, { "callback", sink } };
        Check("staff-broker-own-page-refused", broker.OfferStaff(help, 1) && answers.Count == 1 && (string)answers[0]["reason"] == "not-invokable");
    }

    /// <summary>With --controller: the worker fetches the real capabilities route.</summary>
    private static void StaffAgainstController(CommandWorker worker, string controller, string operatorToken)
    {
        int status;
        var steam = "7656119" + ((DateTime.UtcNow.Ticks + 7) % 10000000000L).ToString("0000000000", CultureInfo.InvariantCulture);
        Call(controller, operatorToken, "PUT", "/v1/commands/subjects/" + steam + "/rank", "{\"rank\":\"moderator\"}", out status);
        Check("controller-staff-assign", status == 200, status.ToString(CultureInfo.InvariantCulture));
        Dictionary<string, object> json;
        string state;
        long at;
        worker.StaffRead(steam, out json, out state, out at);
        Check("controller-staff-loading", state == "loading");
        worker.Step(Environment.TickCount);
        worker.StaffRead(steam, out json, out state, out at);
        Check("controller-staff-ready", state == "ready" && json != null && (string)json["rank"] == "moderator" && (bool)json["staff"], state);
        if (json == null)
        {
            return;
        }

        var snapshot = StaffCaps.Compose(json, state, at, null, new List<string> { "Ore/Ice" });
        var names = new List<string>();
        foreach (var entry in (List<IDictionary<string, object>>)snapshot["commands"])
        {
            names.Add((string)entry["name"]);
        }

        var listed = string.Join(",", names.ToArray());
        Check("controller-staff-commands", listed.Contains("kick") && listed.Contains("mute") && !listed.Contains("ban") && !listed.Contains("give") &&
                                           listed.StartsWith("help,", StringComparison.Ordinal), listed);
        Check("controller-staff-ranks", string.Join(",", ((List<string>)snapshot["ranks"]).ToArray()) == "player",
            string.Join(",", ((List<string>)snapshot["ranks"]).ToArray()));
        var body = Call(controller, operatorToken, "GET", "/v1/commands/capabilities/" + steam, null, out status);
        Check("controller-staff-node-only", status == 403, status + " " + body);
        var player = "7656119" + ((DateTime.UtcNow.Ticks + 9) % 10000000000L).ToString("0000000000", CultureInfo.InvariantCulture);
        worker.StaffRead(player, out json, out state, out at);
        worker.Step(Environment.TickCount);
        worker.StaffRead(player, out json, out state, out at);
        Check("controller-staff-player-not-staff", state == "ready" && json != null && !(bool)json["staff"] && (string)json["rank"] == "player", state);
    }
}

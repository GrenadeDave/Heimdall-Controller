using System;
using System.Collections.Generic;
using System.Globalization;
using Sandbox.Definitions;
using Sandbox.Game.World;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5-19 (COMMANDS.md section 24): the player panel's staff tools, by rank.
    ///
    /// <list type="bullet">
    /// <item><c>heimdall.staff.v1.caps</c> = <c>Func&lt;string, IDictionary&lt;string, object&gt;&gt;</c>:
    /// what the actor may run, from the Controller's <c>decide</c> (cached 30 s),
    /// with each command's form.</item>
    /// <item><c>heimdall.staff.v1.run</c> = <c>Func&lt;IDictionary&lt;string, object&gt;, bool&gt;</c>:
    /// run one command. The form comes from Commands' own table (or the SDK
    /// registration), never the client; the run takes the section 16 invoke path
    /// (authorize, target protection, audit with origin <c>panel-staff</c>).</item>
    /// <item><c>heimdall.staff.v1.items</c> = <c>Func&lt;string, IList&lt;IDictionary&lt;string, object&gt;&gt;&gt;</c>:
    /// "Search all items" for <c>give</c>.</item>
    /// </list>
    /// All three run on the game thread and never block.
    /// </summary>
    public sealed partial class CommandsPlugin
    {
        public const string StaffCapsSlot = "heimdall.staff.v1.caps";
        public const string StaffRunSlot = "heimdall.staff.v1.run";
        public const string StaffItemsSlot = "heimdall.staff.v1.items";

        private readonly StaffItems _staffItems = new StaffItems();
        private Func<string, IDictionary<string, object>> _staffCaps;
        private Func<IDictionary<string, object>, bool> _staffRun;
        private Func<string, IList<IDictionary<string, object>>> _staffItemsSearch;

        private void InstallStaff()
        {
            _staffCaps = StaffCaps;
            _staffRun = StaffRun;
            _staffItemsSearch = StaffItemsSearch;
            AppDomain.CurrentDomain.SetData(StaffCapsSlot, _staffCaps);
            AppDomain.CurrentDomain.SetData(StaffRunSlot, _staffRun);
            AppDomain.CurrentDomain.SetData(StaffItemsSlot, _staffItemsSearch);
        }

        private void UninstallStaff()
        {
            var domain = AppDomain.CurrentDomain;
            if (_staffCaps != null && ReferenceEquals(domain.GetData(StaffCapsSlot), _staffCaps))
            {
                domain.SetData(StaffCapsSlot, null);
            }

            if (_staffRun != null && ReferenceEquals(domain.GetData(StaffRunSlot), _staffRun))
            {
                domain.SetData(StaffRunSlot, null);
            }

            if (_staffItemsSearch != null && ReferenceEquals(domain.GetData(StaffItemsSlot), _staffItemsSearch))
            {
                domain.SetData(StaffItemsSlot, null);
            }

            _staffCaps = null;
            _staffRun = null;
            _staffItemsSearch = null;
        }

        private IDictionary<string, object> StaffCaps(string steamId)
        {
            try
            {
                if (_worker == null || !CommandParser.IsSteamId(steamId))
                {
                    return null;
                }

                Dictionary<string, object> json;
                string state;
                long atMs;
                _worker.StaffRead(steamId, out json, out state, out atMs);
                return global::Heimdall.Native.Commands.StaffCaps.Compose(json, state, atMs, StaffExtensionInfo, GiveChoices());
            }
            catch (Exception error)
            {
                ReportStaffError("caps", error);
                return null;
            }
        }

        private IList<IDictionary<string, object>> StaffItemsSearch(string query)
        {
            try
            {
                EnsureStaffItems();
                return _staffItems.Search(query);
            }
            catch (Exception error)
            {
                ReportStaffError("items", error);
                return null;
            }
        }

        private bool StaffRun(IDictionary<string, object> request)
        {
            try
            {
                return StaffRunCore(request);
            }
            catch (Exception error)
            {
                ReportStaffError("run", error);
                return false;
            }
        }

        private bool StaffRunCore(IDictionary<string, object> request)
        {
            if (request == null || _worker == null || _hookedSession == null)
            {
                return false;
            }

            object value;
            var callback = request.TryGetValue("callback", out value) ? value as Action<IDictionary<string, object>> : null;
            if (callback == null)
            {
                return false;
            }

            // The actor comes from the secure message's sender (as in section 16), never a payload.
            var actor = request.TryGetValue("actorSteamId", out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : null;
            var command = request.TryGetValue("command", out value) ? value as string : null;
            var args = request.TryGetValue("args", out value) ? value as IDictionary<string, object> : null;
            var confirmed = request.TryGetValue("confirmed", out value) && value is bool && (bool)value;
            if (!CommandParser.IsSteamId(actor))
            {
                return Answer(callback, command, "refused", "The request has no player.", "bad-actor", null);
            }

            var form = StaffFormFor(command);
            EnsureStaffItems();
            var plan = StaffForms.Plan(form, args, confirmed, _staffItems.Loaded ? (Func<string, bool>)_staffItems.Contains : null);
            if (plan.Refused)
            {
                _worker.Report("staff-refused", "actor", actor, "command", command ?? string.Empty, "reason", plan.Refusal, "arg", plan.Arg ?? string.Empty);
                return Answer(callback, command, "refused", plan.Text, plan.Refusal, plan.Arg);
            }

            string targetName = null;
            for (var i = 0; i < form.Args.Count; i++)
            {
                if (form.Args[i].Kind != "player" || args == null || !args.ContainsKey(form.Args[i].Name) || args[form.Args[i].Name] == null)
                {
                    continue;
                }

                // A player picker's value must be online on this node.
                var steam = Convert.ToString(args[form.Args[i].Name], CultureInfo.InvariantCulture).Trim();
                var name = OnlineName(steam);
                if (name == null)
                {
                    _worker.Report("staff-refused", "actor", actor, "command", command, "reason", "player-not-here");
                    return Answer(callback, command, "refused", "That player isn't on this server.", "player-not-here", form.Args[i].Name);
                }

                targetName = targetName ?? name;
            }

            if (targetName == null && plan.Subject != null)
            {
                targetName = OnlineName(plan.Subject) ?? plan.Subject;
            }

            var actorId = actor;
            var runName = command;
            var rankChange = command == "promote" || command == "demote";
            var data = new Dictionary<string, object>(StringComparer.Ordinal);
            data["actorSteamId"] = actor;
            data["command"] = command;
            data["arguments"] = plan.Arguments;
            data["targetSubject"] = plan.TargetSubject;
            data["callback"] = (Action<IDictionary<string, object>>)delegate(IDictionary<string, object> result)
            {
                if (_worker != null)
                {
                    _worker.Staff.Invalidate(actorId);
                    if (rankChange)
                    {
                        _worker.Staff.InvalidateAll();
                    }
                }

                var answer = new Dictionary<string, object>(result, StringComparer.Ordinal);
                answer["command"] = runName;
                object status;
                if (answer.TryGetValue("status", out status) && (status as string) == "denied")
                {
                    answer["text"] = StaffForms.DeniedText(answer.ContainsKey("reason") ? answer["reason"] as string : null, targetName);
                }

                callback(answer);
            };
            if (!_invokes.OfferStaff(data, NowMs()))
            {
                return false;
            }

            _worker.Report("staff-run", "actor", actor, "command", command, "arguments", plan.Arguments.Length.ToString(CultureInfo.InvariantCulture));
            return true;
        }

        /// <summary>The form a staff run uses: the built-in table's, or the SDK registration's. Null: not runnable.</summary>
        private StaffForm StaffFormFor(string command)
        {
            if (command == null)
            {
                return null;
            }

            if (command.StartsWith("ext.", StringComparison.Ordinal))
            {
                var extension = _sdk.Find(command);
                return extension != null ? StaffForms.ExtensionForm(extension) : null;
            }

            return StaffForms.Builtin(command);
        }

        private StaffExtension StaffExtensionInfo(string wireName)
        {
            var extension = _sdk.Find(wireName);
            return extension == null ? null : new StaffExtension { Title = extension.Spec.Summary, Usage = extension.Spec.Usage, Form = StaffForms.ExtensionForm(extension) };
        }

        /// <summary>The owner's give list, limited to items this world defines (all of it until the index is built).</summary>
        private IList<string> GiveChoices()
        {
            EnsureStaffItems();
            var choices = new List<string>();
            foreach (var id in _worker.Settings.GiveItems)
            {
                if (!_staffItems.Loaded || _staffItems.Contains(id))
                {
                    choices.Add(id);
                }
            }

            return choices;
        }

        /// <summary>Index the physical item definitions once the session has them.</summary>
        private void EnsureStaffItems()
        {
            if (_staffItems.Loaded || MySession.Static == null || MyDefinitionManager.Static == null)
            {
                return;
            }

            const string prefix = "MyObjectBuilder_";
            var items = new List<KeyValuePair<string, string>>();
            foreach (var definition in MyDefinitionManager.Static.GetPhysicalItemDefinitions())
            {
                if (definition == null)
                {
                    continue;
                }

                var type = definition.Id.TypeId.ToString();
                if (type.StartsWith(prefix, StringComparison.Ordinal))
                {
                    type = type.Substring(prefix.Length);
                }

                items.Add(new KeyValuePair<string, string>(type + "/" + definition.Id.SubtypeName, definition.DisplayNameText));
            }

            _staffItems.Load(items);
            _worker.Report("staff-items-indexed", "count", _staffItems.Count.ToString(CultureInfo.InvariantCulture));
        }

        private static string OnlineName(string steamId)
        {
            if (MySession.Static == null || MySession.Static.Players == null)
            {
                return null;
            }

            foreach (var player in MySession.Static.Players.GetOnlinePlayers())
            {
                if (player.Id.SteamId.ToString(CultureInfo.InvariantCulture) == steamId)
                {
                    return player.DisplayName ?? steamId;
                }
            }

            return null;
        }

        /// <summary>A refusal before the run, answered at once (exactly one callback).</summary>
        private bool Answer(Action<IDictionary<string, object>> callback, string command, string status, string text, string reason, string arg)
        {
            var answer = new Dictionary<string, object>(StringComparer.Ordinal);
            answer["requestId"] = string.Empty;
            answer["status"] = status;
            answer["text"] = text ?? string.Empty;
            answer["reason"] = reason ?? string.Empty;
            answer["rank"] = string.Empty;
            answer["cooldownSeconds"] = string.Empty;
            answer["command"] = command ?? string.Empty;
            if (arg != null)
            {
                answer["arg"] = arg;
            }

            try
            {
                callback(answer);
            }
            catch (Exception error)
            {
                ReportStaffError("callback", error);
            }

            return true;
        }

        private void ReportStaffError(string step, Exception error)
        {
            if (_worker != null)
            {
                _worker.Report("step-error", "step", "staff-" + step, "type", error.GetType().Name);
            }
        }
    }
}

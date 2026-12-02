using System;
using System.Collections.Generic;
using System.Globalization;
using Heimdall.Sdk;
using HeimdallClient;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// L7-04: the Kits page. <c>kits.show</c> is an SDK command (ranks, cooldown,
    /// audit) that reads L5's snapshot slot; <c>kits.claim</c> runs L5's own
    /// catalog command through invoke with [kitId, revision], so the price,
    /// cooldown, season, rank and the one-frame delivery all stay L5's.
    /// <c>kits.icon</c> is the one panel op answered here without a command: it
    /// returns the catalog's public picture for a kit (the same for every
    /// player), so it needs no rank and writes no audit row; the panel's own
    /// gate still limits it.
    /// </summary>
    public sealed partial class PanelPlugin
    {
        private const int MaxIconCache = 64;
        private readonly Dictionary<string, string[]> _icons = new Dictionary<string, string[]>(StringComparer.Ordinal);

        private void RegisterKitCommands()
        {
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "kits")
            {
                Usage = "!panel kits",
                Summary = "The kits you can see: price, cooldown and season.",
                CooldownSeconds = KitsView.CooldownSeconds
            }, Kits));
        }

        private void ResetKits()
        {
            _icons.Clear();
        }

        private void Kits(CommandContext context)
        {
            var slot = AppDomain.CurrentDomain.GetData(KitsView.CatalogSlot) as Func<string, IDictionary<string, object>>;
            if (slot == null)
            {
                context.Fail("Kits are not running on this server.", "no-kits");
                return;
            }

            IDictionary<string, object> data;
            try
            {
                data = slot(context.ActorSteamId.ToString(CultureInfo.InvariantCulture));
            }
            catch (Exception error)
            {
                _report.Write("step-error", "step", "kits-snapshot", "error", error.GetType().Name, "message", error.Message);
                context.Fail("Kits are unavailable right now.", "kits-error");
                return;
            }

            var snapshot = KitsView.Read(data);
            Keep(context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpKits,
                Status = HeimdallPanelMessage.StatusOk,
                Text = snapshot.State == "loading" ? "Loading your kits..." : snapshot.Tiles.Count == 0 ? "There are no kits for you on this server." : string.Empty,
                Meta = KitsView.Meta(snapshot),
                Columns = KitsView.Columns,
                Cells = KitsView.Cells(snapshot)
            });
            context.Reply(KitsView.ChatText(snapshot), "kits;state=" + snapshot.State + ";tiles=" + snapshot.Tiles.Count.ToString(CultureInfo.InvariantCulture));
        }

        /// <summary>kits.icon [kitId, revision]: answered at once, after the gate.</summary>
        private PanelResponse KitIconResponse(string[] args)
        {
            long revision;
            if (args == null || args.Length != 2 || !KitsView.KitId(args[0]) || !long.TryParse(args[1], NumberStyles.None, CultureInfo.InvariantCulture, out revision))
            {
                return new PanelResponse { Op = HeimdallPanelMessage.OpKitIcon, Status = "failed", Text = "Bad icon request.", Meta = "reason=bad-argument" };
            }

            var key = args[0] + ":" + args[1];
            string[] rows;
            if (!_icons.TryGetValue(key, out rows))
            {
                var slot = AppDomain.CurrentDomain.GetData(KitsView.ThumbSlot) as Func<string, byte[]>;
                byte[] png = null;
                try
                {
                    png = slot != null ? slot(args[0]) : null;
                }
                catch (Exception error)
                {
                    _report.Write("step-error", "step", "kits-thumb", "error", error.GetType().Name, "message", error.Message);
                }

                rows = KitIcon.FromPng(png);
                if (_icons.Count >= MaxIconCache)
                {
                    _icons.Clear();
                }

                _icons[key] = rows;
            }

            if (rows == null)
            {
                return new PanelResponse { Op = HeimdallPanelMessage.OpKitIcon, Status = "failed", Text = string.Empty, Meta = "reason=no-icon;kit=" + args[0] + ";revision=" + args[1] };
            }

            return new PanelResponse
            {
                Op = HeimdallPanelMessage.OpKitIcon,
                Status = HeimdallPanelMessage.StatusOk,
                Text = string.Empty,
                Meta = "kit=" + args[0] + ";revision=" + args[1] + ";size=" + KitIcon.Size.ToString(CultureInfo.InvariantCulture),
                Columns = 1,
                Cells = rows
            };
        }
    }
}

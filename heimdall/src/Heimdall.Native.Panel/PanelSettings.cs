using System;
using System.Collections.Generic;

namespace Heimdall.Native.Panel
{
    /// <summary>The panel's owner switches, and where they came from.</summary>
    public sealed class PanelSwitches
    {
        public bool FixEnabled = PanelSettings.DefaultFix;
        public bool GamesEnabled = PanelSettings.DefaultGames;

        /// <summary>default (no slot or no answer yet), slot, or bad-slot (defaults used).</summary>
        public string Source = "default";

        /// <summary>Why the slot was not used, for the report; empty when it was fine or absent.</summary>
        public string Warning = string.Empty;

        /// <summary>Set when HEIMDALL_PANEL_FIX overrode the slot (lab or harness).</summary>
        public bool FixFromEnvironment;

        /// <summary>Set when HEIMDALL_PANEL_GAMES overrode the slot (lab or harness).</summary>
        public bool GamesFromEnvironment;

        /// <summary>L7-07b: the Teleport page's spawn point (world metres); unset by default.</summary>
        public bool SpawnSet;
        public double SpawnX;
        public double SpawnY;
        public double SpawnZ;

        /// <summary>L7-07b: one respawn ship kept per this many hours; 0 (the default) is no limit.</summary>
        public int KeepLimitHours;

        public bool SpawnFromEnvironment;
        public bool KeepFromEnvironment;

        public bool SameAs(PanelSwitches other)
        {
            return other != null && other.FixEnabled == FixEnabled && other.GamesEnabled == GamesEnabled && other.Source == Source && other.Warning == Warning
                && other.SpawnSet == SpawnSet && other.SpawnX == SpawnX && other.SpawnY == SpawnY && other.SpawnZ == SpawnZ && other.KeepLimitHours == KeepLimitHours;
        }
    }

    /// <summary>
    /// L7-07a: the panel's owner switches come from the Controller, because the
    /// supervisor removes every HEIMDALL_* variable from Keen's environment (L3),
    /// so an owner's HEIMDALL_PANEL_FIX or HEIMDALL_PANEL_GAMES never reached a
    /// real server.
    ///
    /// The operator saves them with <c>PUT /v1/panel/settings[?node=]</c> (rows
    /// <c>panel</c> and <c>panel:&lt;node&gt;</c> in command_settings). Commands
    /// fetches its node's value with its other settings and publishes it in the
    /// slot <c>heimdall.commands.v1.panel</c>
    /// (<c>Func&lt;IDictionary&lt;string, object&gt;&gt;</c>, read on call:
    /// <c>fixEnabled</c>, <c>gamesEnabled</c>).
    ///
    /// Precedence: the environment variable when set (the lab's and harness's
    /// override), then the slot, then the defaults (Fix ship on, Games off). A
    /// missing slot, a slot with no answer yet, a throwing slot, or a switch
    /// that is not true or false gives the defaults; the last two are reported.
    /// </summary>
    public static class PanelSettings
    {
        public const string Slot = "heimdall.commands.v1.panel";
        public const bool DefaultFix = true;
        public const bool DefaultGames = false;

        /// <summary>Calls the slot (null: none), then applies the environment overrides.</summary>
        public static PanelSwitches Load(Func<IDictionary<string, object>> slot, string fixEnvironment, string gamesEnvironment)
        {
            return Load(slot, fixEnvironment, gamesEnvironment, null, null);
        }

        /// <summary>
        /// As <see cref="Load(Func{IDictionary{string, object}}, string, string)"/>, with the lab's
        /// HEIMDALL_PANEL_SPAWN ("x,y,z") and HEIMDALL_PANEL_KEEP_LIMIT_HOURS overrides (L7-07b).
        /// </summary>
        public static PanelSwitches Load(Func<IDictionary<string, object>> slot, string fixEnvironment, string gamesEnvironment, string spawnEnvironment, string keepEnvironment)
        {
            PanelSwitches switches;
            if (slot == null)
            {
                switches = new PanelSwitches();
            }
            else
            {
                IDictionary<string, object> answer;
                try
                {
                    answer = slot();
                }
                catch (Exception error)
                {
                    switches = Bad("the slot threw " + error.GetType().Name);
                    return OverrideMore(Override(switches, fixEnvironment, gamesEnvironment), spawnEnvironment, keepEnvironment);
                }

                switches = FromSlot(answer);
            }

            return OverrideMore(Override(switches, fixEnvironment, gamesEnvironment), spawnEnvironment, keepEnvironment);
        }

        /// <summary>The lab's spawn and keep-limit variables win when set and valid (as the plugin always parsed them).</summary>
        public static PanelSwitches OverrideMore(PanelSwitches switches, string spawnEnvironment, string keepEnvironment)
        {
            double x, y, z;
            if (!string.IsNullOrEmpty(spawnEnvironment) && TeleportRules.TryParseSpawn(spawnEnvironment, out x, out y, out z))
            {
                switches.SpawnSet = true;
                switches.SpawnX = x;
                switches.SpawnY = y;
                switches.SpawnZ = z;
                switches.SpawnFromEnvironment = true;
            }

            int hours;
            if (!string.IsNullOrEmpty(keepEnvironment) && int.TryParse(keepEnvironment, System.Globalization.NumberStyles.None, System.Globalization.CultureInfo.InvariantCulture, out hours)
                && hours >= 0 && hours <= KeepRules.MaxLimitHours)
            {
                switches.KeepLimitHours = hours;
                switches.KeepFromEnvironment = true;
            }

            return switches;
        }

        /// <summary>The slot's answer: its switches, or the defaults (with a warning when it is wrong).</summary>
        public static PanelSwitches FromSlot(IDictionary<string, object> data)
        {
            if (data == null)
            {
                // Commands has not fetched its settings yet, or this Controller has none.
                return new PanelSwitches();
            }

            var switches = new PanelSwitches { Source = "slot" };
            object value;
            if (data.TryGetValue("fixEnabled", out value) && value != null)
            {
                if (!(value is bool))
                {
                    return Bad("fixEnabled is not true or false");
                }

                switches.FixEnabled = (bool)value;
            }

            if (data.TryGetValue("gamesEnabled", out value) && value != null)
            {
                if (!(value is bool))
                {
                    return Bad("gamesEnabled is not true or false");
                }

                switches.GamesEnabled = (bool)value;
            }

            // L7-07b: optional; missing or null means unset.
            if (data.TryGetValue("spawn", out value) && value != null)
            {
                // L5-11's slot hands it over as double[3]; {x, y, z} is accepted too.
                double x, y, z;
                if (!Point(value, out x, out y, out z))
                {
                    return Bad("spawn is not three coordinates in range");
                }

                switches.SpawnSet = true;
                switches.SpawnX = x;
                switches.SpawnY = y;
                switches.SpawnZ = z;
            }

            if (data.TryGetValue("keepLimitHours", out value) && value != null)
            {
                double hours;
                if (!Number(value, out hours) || hours < 0 || hours != Math.Floor(hours) || double.IsInfinity(hours))
                {
                    return Bad("keepLimitHours is not a whole number from 0 to " + KeepRules.MaxLimitHours);
                }

                if (hours > KeepRules.MaxLimitHours)
                {
                    // L7-10: a value stored before 0-168 applied everywhere is read as 168,
                    // keeping the other switches (the Controller's GET says the same).
                    switches.Warning = "keepLimitHours " + hours.ToString("0", System.Globalization.CultureInfo.InvariantCulture)
                        + " is over the " + KeepRules.MaxLimitHours + "-hour maximum; read as " + KeepRules.MaxLimitHours;
                    hours = KeepRules.MaxLimitHours;
                }

                switches.KeepLimitHours = (int)hours;
            }

            return switches;
        }

        private static bool Point(object value, out double x, out double y, out double z)
        {
            x = y = z = 0;
            var named = value as IDictionary<string, object>;
            if (named != null)
            {
                return Coordinate(named, "x", out x) && Coordinate(named, "y", out y) && Coordinate(named, "z", out z);
            }

            var list = value as System.Collections.IList;
            if (list == null || list.Count != 3)
            {
                return false;
            }

            return InRange(list[0], out x) && InRange(list[1], out y) && InRange(list[2], out z);
        }

        private static bool InRange(object raw, out double value)
        {
            return Number(raw, out value) && !double.IsNaN(value) && !double.IsInfinity(value) && Math.Abs(value) <= TeleportRules.CoordinateLimit;
        }

        private static bool Coordinate(IDictionary<string, object> point, string key, out double value)
        {
            object raw;
            value = 0;
            return point.TryGetValue(key, out raw) && Number(raw, out value) && !double.IsNaN(value) && !double.IsInfinity(value)
                && Math.Abs(value) <= TeleportRules.CoordinateLimit;
        }

        /// <summary>A JSON number as the slot may hand it over (int, long, decimal or double), never a string or bool.</summary>
        private static bool Number(object raw, out double value)
        {
            value = 0;
            if (raw is int || raw is long || raw is decimal || raw is double || raw is float)
            {
                value = Convert.ToDouble(raw, System.Globalization.CultureInfo.InvariantCulture);
                return true;
            }

            return false;
        }

        /// <summary>A set (non-empty) environment variable wins over the slot: the lab's and harness's switch.</summary>
        public static PanelSwitches Override(PanelSwitches switches, string fixEnvironment, string gamesEnvironment)
        {
            if (!string.IsNullOrEmpty(fixEnvironment))
            {
                switches.FixEnabled = FixRules.SwitchOn(fixEnvironment);
                switches.FixFromEnvironment = true;
            }

            if (!string.IsNullOrEmpty(gamesEnvironment))
            {
                switches.GamesEnabled = GamesView.SwitchOn(gamesEnvironment);
                switches.GamesFromEnvironment = true;
            }

            return switches;
        }

        private static PanelSwitches Bad(string why)
        {
            return new PanelSwitches { Source = "bad-slot", Warning = why };
        }
    }
}

using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Security.Cryptography;
using System.Text;
using System.Web.Script.Serialization;

namespace Heimdall.Native.Commands
{
    /// <summary>The operator's <c>respawn</c> setting (Controller-validated).</summary>
    public sealed class RespawnSettings
    {
        public bool Enabled;
        public int MaxFactions = 3;
        public bool IncludeAllies;
        public int CooldownSeconds = 120;
        public int MinBlocks = 1;
        public bool LeadersMayGrant;

        public static RespawnSettings Parse(Dictionary<string, object> json)
        {
            var settings = new RespawnSettings();
            if (json == null)
            {
                return settings;
            }

            settings.Enabled = Flag(json, "enabled");
            settings.MaxFactions = Clamp(Number(json, "maxFactions", 3), 1, 16);
            settings.IncludeAllies = Flag(json, "includeAllies");
            settings.CooldownSeconds = Clamp(Number(json, "cooldownSeconds", 120), 0, 86400);
            settings.MinBlocks = Clamp(Number(json, "minBlocks", 1), 1, 100000);
            settings.LeadersMayGrant = Flag(json, "leadersMayGrant");
            return settings;
        }

        private static bool Flag(Dictionary<string, object> json, string key)
        {
            object value;
            return json.TryGetValue(key, out value) && value is bool && (bool)value;
        }

        private static int Number(Dictionary<string, object> json, string key, int fallback)
        {
            object value;
            try
            {
                return json.TryGetValue(key, out value) && value != null ? Convert.ToInt32(value, CultureInfo.InvariantCulture) : fallback;
            }
            catch (Exception)
            {
                return fallback;
            }
        }

        private static int Clamp(int value, int low, int high)
        {
            return value < low ? low : value > high ? high : value;
        }
    }

    /// <summary>
    /// One shared spawn point. Custom Data is only the request; this record is
    /// the permission, and it names the identity that granted it. It is valid
    /// only while every recorded fact still holds.
    /// </summary>
    public sealed class RespawnGrant
    {
        public long Block;
        public long Grid;
        public string Name = string.Empty;
        public long Grantor;
        public string GrantorSteam = string.Empty;
        public long GrantorFaction;
        public string GrantorFactionTag = string.Empty;
        public string ShareMode = string.Empty;
        public List<long> Factions = new List<long>();
        public List<string> Tags = new List<string>();
        public long AtUnixMs;
        public string DataHash = string.Empty;
    }

    /// <summary>What the game says about a spawn block right now (engine-free).</summary>
    public sealed class SpawnBlockFacts
    {
        /// <summary>The spawn block's entity ID.</summary>
        public long Block;
        public bool Exists;
        public long Grid;
        public string Name = string.Empty;
        public long Owner;
        public string ShareMode = string.Empty;
        public bool Functional;
        public int GridBlocks;
        public string DataHash = string.Empty;

        /// <summary>The owner's faction now (0 = none).</summary>
        public long OwnerFaction;
    }

    /// <summary>Who changed a spawn block's Custom Data, as far as the server can tell.</summary>
    public sealed class CustomDataEditor
    {
        /// <summary>0 when the change did not come from a player's client (a mod, a script, the server).</summary>
        public long Identity;
        public ulong Steam;
        public bool IsOwner;

        /// <summary>A leader or founder of the block owner's faction.</summary>
        public bool IsOwnerFactionLeader;
    }

    public enum RespawnDecision
    {
        Ignored,
        Granted,
        Revoked,
        Refused
    }

    /// <summary>
    /// L5 slice H: the rules of shared faction respawn (engine-free, so the
    /// offline suite can drive them). Designed against the "trojan
    /// horse": a tag line that outlives an ownership change grants nothing.
    /// </summary>
    public static class RespawnRules
    {
        public const string Header = "[Heimdall.Respawn]";
        public const int MaxTagChars = 8;

        /// <summary>
        /// The tags of the first <c>[Heimdall.Respawn] allow=A,B</c> line, upper-cased,
        /// de-duplicated, in order; null when there is no such line.
        /// </summary>
        public static List<string> ParseTags(string customData)
        {
            if (string.IsNullOrEmpty(customData))
            {
                return null;
            }

            foreach (var raw in customData.Split('\n'))
            {
                var line = raw.Trim();
                if (!line.StartsWith(Header, StringComparison.OrdinalIgnoreCase))
                {
                    continue;
                }

                var rest = line.Substring(Header.Length).Trim();
                if (!rest.StartsWith("allow", StringComparison.OrdinalIgnoreCase))
                {
                    return new List<string>();
                }

                rest = rest.Substring(5).TrimStart();
                if (!rest.StartsWith("="))
                {
                    return new List<string>();
                }

                var tags = new List<string>();
                foreach (var part in rest.Substring(1).Split(',', ';', ' '))
                {
                    var tag = part.Trim().ToUpperInvariant();
                    if (tag.Length > 0 && tag.Length <= MaxTagChars && IsTag(tag) && !tags.Contains(tag))
                    {
                        tags.Add(tag);
                    }
                }

                return tags;
            }

            return null;
        }

        private static bool IsTag(string tag)
        {
            foreach (var c in tag)
            {
                if (!((c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9')))
                {
                    return false;
                }
            }

            return true;
        }

        public static string Hash(string value)
        {
            using (var sha = SHA256.Create())
            {
                var bytes = sha.ComputeHash(new UTF8Encoding(false).GetBytes(value ?? string.Empty));
                var text = new StringBuilder(64);
                foreach (var b in bytes)
                {
                    text.Append(b.ToString("x2", CultureInfo.InvariantCulture));
                }

                return text.ToString();
            }
        }

        /// <summary>
        /// Why <paramref name="grant"/> no longer holds, or null while it does. Run on
        /// every respawn check and by the periodic sweep, so a changed fact never
        /// leaves a window.
        /// </summary>
        public static string Invalid(RespawnGrant grant, SpawnBlockFacts facts)
        {
            if (facts == null || !facts.Exists)
            {
                return "block-removed";
            }

            if (facts.Grid != grant.Grid)
            {
                return "grid-changed";
            }

            if (facts.Owner != grant.Grantor)
            {
                return "ownership-changed";
            }

            if (facts.ShareMode != grant.ShareMode)
            {
                return "share-mode-changed";
            }

            if (facts.OwnerFaction != grant.GrantorFaction)
            {
                return "owner-left-faction";
            }

            if (facts.DataHash != grant.DataHash)
            {
                return "custom-data-changed";
            }

            if (!facts.Functional)
            {
                return "block-not-functional";
            }

            return null;
        }

        /// <summary>
        /// A Custom Data change on a spawn block. Only the owner (or, if the operator
        /// allows it, a leader of the owner's faction) editing from their own client can
        /// create or change a grant; any other change revokes it.
        /// </summary>
        public static RespawnDecision OnEdit(RespawnBook book, SpawnBlockFacts facts, CustomDataEditor editor, string customData,
            Func<string, long> factionOfTag, Func<long, string> tagOfFaction, string grantorSteam, RespawnSettings settings, long nowUnixMs,
            out string reason, out RespawnGrant grant)
        {
            reason = null;
            grant = null;
            var existing = book.Find(facts.Block);
            var tags = ParseTags(customData);
            var allowed = editor != null && editor.Identity != 0 && (editor.IsOwner || (settings.LeadersMayGrant && editor.IsOwnerFactionLeader));
            if (!allowed)
            {
                if (existing != null)
                {
                    reason = editor == null || editor.Identity == 0 ? "custom-data-edited-by-server" : "custom-data-edited-by-other";
                    grant = book.Revoke(existing.Block);
                    return RespawnDecision.Revoked;
                }

                if (tags != null && tags.Count > 0)
                {
                    reason = "not-the-owner";
                    return RespawnDecision.Refused;
                }

                return RespawnDecision.Ignored;
            }

            if (tags == null || tags.Count == 0)
            {
                if (existing != null)
                {
                    reason = "owner-removed";
                    grant = book.Revoke(existing.Block);
                    return RespawnDecision.Revoked;
                }

                return RespawnDecision.Ignored;
            }

            if (!settings.Enabled)
            {
                reason = "respawn-sharing-off";
                if (existing != null)
                {
                    grant = book.Revoke(existing.Block);
                    return RespawnDecision.Revoked;
                }

                return RespawnDecision.Refused;
            }

            if (facts.GridBlocks < settings.MinBlocks)
            {
                reason = "grid-too-small";
                if (existing != null)
                {
                    grant = book.Revoke(existing.Block);
                    return RespawnDecision.Revoked;
                }

                return RespawnDecision.Refused;
            }

            if (!facts.Functional)
            {
                reason = "block-not-functional";
                return RespawnDecision.Refused;
            }

            var next = new RespawnGrant
            {
                Block = facts.Block,
                Grid = facts.Grid,
                Name = facts.Name,
                Grantor = facts.Owner,
                GrantorSteam = grantorSteam ?? string.Empty,
                GrantorFaction = facts.OwnerFaction,
                GrantorFactionTag = facts.OwnerFaction != 0 ? (tagOfFaction(facts.OwnerFaction) ?? string.Empty) : string.Empty,
                ShareMode = facts.ShareMode,
                AtUnixMs = nowUnixMs,
                DataHash = facts.DataHash
            };
            foreach (var tag in tags)
            {
                if (next.Factions.Count >= settings.MaxFactions)
                {
                    break;
                }

                var faction = factionOfTag(tag);
                if (faction != 0 && faction != facts.OwnerFaction && !next.Factions.Contains(faction))
                {
                    next.Factions.Add(faction);
                    next.Tags.Add(tag);
                }
            }

            if (next.Factions.Count == 0)
            {
                reason = "no-known-faction";
                if (existing != null)
                {
                    grant = book.Revoke(existing.Block);
                    return RespawnDecision.Revoked;
                }

                return RespawnDecision.Refused;
            }

            book.Put(next);
            grant = next;
            reason = existing == null ? "owner-granted" : "owner-changed-grant";
            return RespawnDecision.Granted;
        }

        /// <summary>
        /// May <paramref name="playerFaction"/> respawn at a block it would not otherwise
        /// be offered? <paramref name="relationIsFriendly"/> tells whether that faction is
        /// friendly with the grantor's.
        /// </summary>
        public static string Refusal(RespawnGrant grant, SpawnBlockFacts facts, long player, long playerFaction, bool relationIsFriendly,
            RespawnSettings settings, RespawnBook book, long nowUnixMs)
        {
            if (!settings.Enabled)
            {
                return "respawn-sharing-off";
            }

            var invalid = Invalid(grant, facts);
            if (invalid != null)
            {
                return invalid;
            }

            if (playerFaction == 0)
            {
                return "player-not-in-faction";
            }

            if (!grant.Factions.Contains(playerFaction) && !(settings.IncludeAllies && relationIsFriendly))
            {
                return "faction-not-allowed";
            }

            if (book.CoolingDown(player, grant.Block, nowUnixMs))
            {
                return "cooldown";
            }

            return null;
        }
    }

    /// <summary>The node's grants and cooldowns, with a JSON file so a restart keeps them.</summary>
    public sealed class RespawnBook
    {
        public const string Schema = "heimdall.respawn-grants.v1";
        public const int MaxGrants = 256;
        private readonly Dictionary<long, RespawnGrant> _grants = new Dictionary<long, RespawnGrant>();
        private readonly Dictionary<string, long> _cooldowns = new Dictionary<string, long>();
        private readonly object _gate = new object();

        public int Count
        {
            get { lock (_gate) { return _grants.Count; } }
        }

        public RespawnGrant Find(long block)
        {
            lock (_gate)
            {
                RespawnGrant grant;
                return block != 0 && _grants.TryGetValue(block, out grant) ? grant : null;
            }
        }

        public bool Put(RespawnGrant grant)
        {
            lock (_gate)
            {
                if (!_grants.ContainsKey(grant.Block) && _grants.Count >= MaxGrants)
                {
                    return false;
                }

                _grants[grant.Block] = grant;
                return true;
            }
        }

        public RespawnGrant Revoke(long block)
        {
            lock (_gate)
            {
                RespawnGrant grant;
                if (_grants.TryGetValue(block, out grant))
                {
                    _grants.Remove(block);
                }

                return grant;
            }
        }

        public List<RespawnGrant> All()
        {
            lock (_gate)
            {
                return new List<RespawnGrant>(_grants.Values);
            }
        }

        public void StartCooldown(long player, long block, long untilUnixMs)
        {
            lock (_gate)
            {
                _cooldowns[player.ToString(CultureInfo.InvariantCulture) + ":" + block.ToString(CultureInfo.InvariantCulture)] = untilUnixMs;
                if (_cooldowns.Count > 4096)
                {
                    _cooldowns.Clear();
                }
            }
        }

        public bool CoolingDown(long player, long block, long nowUnixMs)
        {
            lock (_gate)
            {
                long until;
                return _cooldowns.TryGetValue(player.ToString(CultureInfo.InvariantCulture) + ":" + block.ToString(CultureInfo.InvariantCulture), out until) && until > nowUnixMs;
            }
        }

        public void Save(string path)
        {
            if (string.IsNullOrEmpty(path))
            {
                return;
            }

            var list = new List<object>();
            foreach (var grant in All())
            {
                var entry = new Dictionary<string, object>();
                entry["block"] = grant.Block.ToString(CultureInfo.InvariantCulture);
                entry["grid"] = grant.Grid.ToString(CultureInfo.InvariantCulture);
                entry["name"] = grant.Name;
                entry["grantor"] = grant.Grantor.ToString(CultureInfo.InvariantCulture);
                entry["grantorSteam"] = grant.GrantorSteam;
                entry["grantorFaction"] = grant.GrantorFaction.ToString(CultureInfo.InvariantCulture);
                entry["grantorFactionTag"] = grant.GrantorFactionTag;
                entry["shareMode"] = grant.ShareMode;
                var factions = new List<string>();
                foreach (var id in grant.Factions)
                {
                    factions.Add(id.ToString(CultureInfo.InvariantCulture));
                }

                entry["factions"] = factions;
                entry["tags"] = grant.Tags;
                entry["atUnixMs"] = grant.AtUnixMs;
                entry["dataHash"] = grant.DataHash;
                list.Add(entry);
            }

            var body = new Dictionary<string, object>();
            body["schema"] = Schema;
            body["grants"] = list;
            var temp = path + ".tmp";
            File.WriteAllText(temp, new JavaScriptSerializer().Serialize(body), new UTF8Encoding(false));
            if (File.Exists(path))
            {
                File.Replace(temp, path, null);
            }
            else
            {
                File.Move(temp, path);
            }
        }

        /// <summary>Load saved grants (each is re-validated against the world before use).</summary>
        public int Load(string path)
        {
            if (string.IsNullOrEmpty(path) || !File.Exists(path) || new FileInfo(path).Length > 1024 * 1024)
            {
                return 0;
            }

            Dictionary<string, object> body;
            try
            {
                body = new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(File.ReadAllText(path));
            }
            catch (Exception)
            {
                return 0;
            }

            object grants;
            if (body == null || !Equals(body.ContainsKey("schema") ? body["schema"] : null, Schema) || !body.TryGetValue("grants", out grants) || !(grants is ArrayList))
            {
                return 0;
            }

            var loaded = 0;
            foreach (var item in (ArrayList)grants)
            {
                var entry = item as Dictionary<string, object>;
                if (entry == null)
                {
                    continue;
                }

                var grant = new RespawnGrant
                {
                    Block = Long(entry, "block"),
                    Grid = Long(entry, "grid"),
                    Name = Text(entry, "name"),
                    Grantor = Long(entry, "grantor"),
                    GrantorSteam = Text(entry, "grantorSteam"),
                    GrantorFaction = Long(entry, "grantorFaction"),
                    GrantorFactionTag = Text(entry, "grantorFactionTag"),
                    ShareMode = Text(entry, "shareMode"),
                    AtUnixMs = Long(entry, "atUnixMs"),
                    DataHash = Text(entry, "dataHash")
                };
                object list;
                if (entry.TryGetValue("factions", out list) && list is ArrayList)
                {
                    foreach (var id in (ArrayList)list)
                    {
                        long faction;
                        if (long.TryParse(Convert.ToString(id, CultureInfo.InvariantCulture), NumberStyles.Integer, CultureInfo.InvariantCulture, out faction) && faction != 0)
                        {
                            grant.Factions.Add(faction);
                        }
                    }
                }

                if (entry.TryGetValue("tags", out list) && list is ArrayList)
                {
                    foreach (var tag in (ArrayList)list)
                    {
                        grant.Tags.Add(Convert.ToString(tag, CultureInfo.InvariantCulture));
                    }
                }

                if (grant.Block != 0 && grant.Grantor != 0 && grant.Factions.Count > 0 && Put(grant))
                {
                    loaded++;
                }
            }

            return loaded;
        }

        private static long Long(Dictionary<string, object> entry, string key)
        {
            long value;
            return long.TryParse(Text(entry, key), NumberStyles.Integer, CultureInfo.InvariantCulture, out value) ? value : 0;
        }

        private static string Text(Dictionary<string, object> entry, string key)
        {
            object value;
            return entry.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
        }
    }
}

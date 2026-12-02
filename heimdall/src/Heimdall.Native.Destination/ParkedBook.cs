using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;

namespace Heimdall.Native.Destination
{
    /// <summary>One parked character this node holds for an offline player (L1-22).</summary>
    public sealed class ParkedRecord
    {
        /// <summary>The player row's logical ID (32 hex), the key of the record.</summary>
        public string LogicalId = string.Empty;

        /// <summary>The character's entity ID in this world.</summary>
        public long EntityId;

        public ulong Steam;

        /// <summary>This world's identity for <see cref="Steam"/>.</summary>
        public long Identity;

        public string Name = string.Empty;

        /// <summary>The character fingerprint committed for the arrival.</summary>
        public string Digest = string.Empty;

        /// <summary>The arrived character as Keen's protobuf builder, base64 (what a restore spawns).</summary>
        public string Builder = string.Empty;

        public long ParkedUnixMs;
    }

    /// <summary>What the keeper does with one record on a check.</summary>
    public enum ParkedAction
    {
        /// <summary>Nothing to do now (the Controller can't be read, or a transfer is in flight).</summary>
        Wait,

        /// <summary>The character is here: protect it, link it to its identity, keep it off the trash timer.</summary>
        Reapply,

        /// <summary>This node owns the character and it is gone: spawn it again from the record.</summary>
        Restore,

        /// <summary>The player took it over, or it moved to another node: forget the record.</summary>
        Release
    }

    /// <summary>The Controller's view of the player row (GET /v1/authority/{id}).</summary>
    public sealed class ParkedAuthority
    {
        /// <summary>False when the Controller gave no usable answer (down, refused, 404).</summary>
        public bool Known;

        public string Phase = string.Empty;
        public string OwnerNode = string.Empty;

        public static ParkedAuthority Unknown()
        {
            return new ParkedAuthority();
        }

        public static ParkedAuthority From(BridgeResult result)
        {
            if (result == null || result.Outcome != BridgeOutcome.Accepted || result.Json == null)
            {
                return Unknown();
            }

            var phase = result.Field("phase");
            var owner = result.Field("owner_node");
            if (string.IsNullOrEmpty(phase) || string.IsNullOrEmpty(owner))
            {
                return Unknown();
            }

            return new ParkedAuthority { Known = true, Phase = phase, OwnerNode = owner };
        }
    }

    /// <summary>
    /// L1-22: the parked characters a destination holds, kept on disk so the
    /// protection survives a restart (BRIDGE-CHANNEL F2, known gap 3).
    ///
    /// A record is written when a character arrives parked and removed when
    /// the player takes it over or the row's owner moves to another node.
    /// On every start the keeper re-applies each record before Keen's
    /// offline-character cleanup can act, and spawns a record again only when
    /// the Controller says this node owns the row with no transfer in flight.
    /// The file is replaced atomically (write, flush, replace). Engine free:
    /// the keeper (<see cref="ParkedKeeper"/>) is the game side.
    /// </summary>
    public sealed class ParkedBook
    {
        public const string FileName = "parked-characters.json";
        public const string Schema = "heimdall.parked-characters.v1";

        private readonly object _gate = new object();
        private readonly string _path;
        private readonly Dictionary<string, ParkedRecord> _records = new Dictionary<string, ParkedRecord>(StringComparer.OrdinalIgnoreCase);

        public ParkedBook(string directory)
        {
            _path = Path.Combine(directory, FileName);
            Directory.CreateDirectory(directory);
            Load();
        }

        public string FilePath
        {
            get { return _path; }
        }

        /// <summary>True if the file was present but could not be read (the keeper then restores nothing).</summary>
        public bool Unreadable { get; private set; }

        public List<ParkedRecord> All()
        {
            lock (_gate)
            {
                return new List<ParkedRecord>(_records.Values);
            }
        }

        public ParkedRecord Find(string logicalId)
        {
            lock (_gate)
            {
                ParkedRecord record;
                return _records.TryGetValue(logicalId ?? string.Empty, out record) ? record : null;
            }
        }

        /// <summary>Add or replace the record for its row, durably.</summary>
        public void Put(ParkedRecord record)
        {
            if (record == null || string.IsNullOrEmpty(record.LogicalId))
            {
                throw new ArgumentException("record needs a logical id");
            }

            lock (_gate)
            {
                _records[record.LogicalId] = record;
                Save();
            }
        }

        /// <summary>Forget a row's record, durably. True if there was one.</summary>
        public bool Remove(string logicalId)
        {
            lock (_gate)
            {
                if (!_records.Remove(logicalId ?? string.Empty))
                {
                    return false;
                }

                Save();
                return true;
            }
        }

        /// <summary>
        /// The keeper's rule for one record.
        /// <list type="bullet">
        /// <item>A player controls the character: release (they arrived).</item>
        /// <item>The Controller can't be read: protect what is here, restore nothing.</item>
        /// <item>Another node owns the row: release once the character is gone
        ///   (the source's own removal closes it; until then keep protecting).</item>
        /// <item>This node owns it at rest (SourceOwns, DestinationSaved,
        ///   SourceRetired): protect it, or spawn it again if it is missing.</item>
        /// <item>This node owns it mid-transfer: protect it, never restore.</item>
        /// </list>
        /// </summary>
        public static ParkedAction Decide(bool present, bool controlled, ParkedAuthority authority, string node)
        {
            if (present && controlled)
            {
                return ParkedAction.Release;
            }

            if (authority == null || !authority.Known)
            {
                return present ? ParkedAction.Reapply : ParkedAction.Wait;
            }

            if (!string.Equals(authority.OwnerNode, node, StringComparison.Ordinal))
            {
                return present ? ParkedAction.Reapply : ParkedAction.Release;
            }

            if (present)
            {
                return ParkedAction.Reapply;
            }

            return AtRest(authority.Phase) ? ParkedAction.Restore : ParkedAction.Wait;
        }

        /// <summary>Phases where the owner holds the only copy and nothing is moving it.</summary>
        public static bool AtRest(string phase)
        {
            return phase == "SourceOwns" || phase == "DestinationSaved" || phase == "SourceRetired";
        }

        private void Load()
        {
            if (!File.Exists(_path))
            {
                return;
            }

            try
            {
                var data = BridgeClient.Serializer().Deserialize<Dictionary<string, object>>(File.ReadAllText(_path, Encoding.UTF8));
                object schema;
                object list;
                if (data == null || !data.TryGetValue("schema", out schema) || Convert.ToString(schema, CultureInfo.InvariantCulture) != Schema ||
                    !data.TryGetValue("characters", out list) || !(list is System.Collections.IEnumerable))
                {
                    Unreadable = true;
                    return;
                }

                foreach (var item in (System.Collections.IEnumerable)list)
                {
                    var map = item as Dictionary<string, object>;
                    if (map == null)
                    {
                        continue;
                    }

                    var record = new ParkedRecord
                    {
                        LogicalId = Text(map, "logicalId"),
                        EntityId = Long(map, "entityId"),
                        Steam = (ulong)Long(map, "steam"),
                        Identity = Long(map, "identity"),
                        Name = Text(map, "name"),
                        Digest = Text(map, "digest"),
                        Builder = Text(map, "builder"),
                        ParkedUnixMs = Long(map, "parkedUnixMs")
                    };
                    if (record.LogicalId.Length > 0 && record.EntityId != 0)
                    {
                        _records[record.LogicalId] = record;
                    }
                }
            }
            catch (Exception)
            {
                Unreadable = true;
            }
        }

        private void Save()
        {
            var list = new List<object>();
            foreach (var record in _records.Values)
            {
                list.Add(new Dictionary<string, object>
                {
                    { "logicalId", record.LogicalId },
                    { "entityId", record.EntityId.ToString(CultureInfo.InvariantCulture) },
                    { "steam", record.Steam.ToString(CultureInfo.InvariantCulture) },
                    { "identity", record.Identity.ToString(CultureInfo.InvariantCulture) },
                    { "name", record.Name },
                    { "digest", record.Digest },
                    { "builder", record.Builder },
                    { "parkedUnixMs", record.ParkedUnixMs.ToString(CultureInfo.InvariantCulture) }
                });
            }

            var json = BridgeClient.Serializer().Serialize(new Dictionary<string, object> { { "schema", Schema }, { "characters", list } });
            var temporary = _path + ".tmp";
            using (var stream = new FileStream(temporary, FileMode.Create, FileAccess.Write, FileShare.None))
            {
                var bytes = new UTF8Encoding(false).GetBytes(json);
                stream.Write(bytes, 0, bytes.Length);
                stream.Flush(true);
            }

            if (File.Exists(_path))
            {
                File.Replace(temporary, _path, null);
            }
            else
            {
                File.Move(temporary, _path);
            }

            Unreadable = false;
        }

        private static string Text(Dictionary<string, object> map, string key)
        {
            object value;
            return map.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
        }

        private static long Long(Dictionary<string, object> map, string key)
        {
            long value;
            var text = Text(map, key);
            if (long.TryParse(text, NumberStyles.Integer, CultureInfo.InvariantCulture, out value))
            {
                return value;
            }

            ulong unsigned;
            return ulong.TryParse(text, NumberStyles.Integer, CultureInfo.InvariantCulture, out unsigned) ? unchecked((long)unsigned) : 0;
        }
    }
}

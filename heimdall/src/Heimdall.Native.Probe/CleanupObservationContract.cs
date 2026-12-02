using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;

namespace Heimdall.Native.Probe
{
    /// <summary>
    /// The versioned, read-only cleanup observation. The Rust Controller
    /// deserializes this exact JSON and feeds its snapshot to the F17 evaluator.
    /// This file has no engine references so the verification driver can compile
    /// it on its own and validate the shared fixture.
    /// </summary>
    public static class CleanupObservationContract
    {
        public const string Name = "heimdall.cleanup.observation";
        public const int SchemaVersion = 1;
        public const string PreviewName = "heimdall.cleanup.preview";
    }

    public sealed class CleanupObservation
    {
        public string ClusterId;
        public CleanupObservationSource Source;
        public long FreshForMs;
        public long CapturedAtUnixMs;
        public List<CleanupSignal> Signals = new List<CleanupSignal>();
        public List<CleanupZone> Zones = new List<CleanupZone>();
        public List<CleanupGroup> Groups = new List<CleanupGroup>();
        public List<CleanupItem> Items = new List<CleanupItem>();
        public List<CleanupPlayer> Players = new List<CleanupPlayer>();
        public List<CleanupArchive> Archives = new List<CleanupArchive>();
        public List<CleanupProvider> Providers = new List<CleanupProvider>();
        public List<string> Unverified = new List<string>();
        public CleanupCost Cost = new CleanupCost();

        public string ToJson()
        {
            var writer = new JsonWriter();
            writer.BeginObject();
            writer.String("contract", CleanupObservationContract.Name);
            writer.Number("schemaVersion", CleanupObservationContract.SchemaVersion);

            writer.Object("source");
            if (Source != null)
            {
                writer.String("nodeId", Source.NodeId);
                writer.String("sessionId", Source.SessionId);
                writer.String("worldPath", Source.WorldPath);
                writer.String("worldId", Source.WorldId);
                writer.String("engine", Source.Engine);
                writer.String("plugin", Source.Plugin);
                writer.Number("threadId", Source.ThreadId);
                writer.String("threadName", Source.ThreadName);
                writer.Number("elapsedPlayTimeMs", Source.ElapsedPlayTimeMs);
                writer.Number("simulationFrame", Source.SimulationFrame);
            }
            writer.EndObject();

            writer.String("clusterId", ClusterId);
            writer.Number("freshForMs", FreshForMs);

            writer.Object("snapshot");
            writer.Number("schemaVersion", CleanupObservationContract.SchemaVersion);
            writer.String("clusterId", ClusterId);
            writer.Number("capturedAtUnixMs", CapturedAtUnixMs);

            writer.Array("signals");
            foreach (var signal in Signals)
            {
                writer.BeginObject();
                writer.String("id", signal.Id);
                writer.String("source", signal.Source);
                writer.Number("observedAtUnixMs", signal.ObservedAtUnixMs);
                writer.Number("staleAfterMs", signal.StaleAfterMs);
                writer.EndObject();
            }
            writer.EndArray();

            writer.Array("zones");
            foreach (var zone in Zones)
            {
                writer.BeginObject();
                writer.String("id", zone.Id);
                writer.String("provider", zone.Provider);
                writer.String("kind", zone.Kind);
                writer.Vector("center", zone.Center);
                writer.Number("radiusM", zone.RadiusM);
                writer.String("owner", zone.Owner);
                writer.Bool("active", zone.Active);
                writer.EndObject();
            }
            writer.EndArray();

            writer.Array("gridGroups");
            foreach (var group in Groups)
            {
                writer.BeginObject();
                writer.String("id", group.Id);
                writer.String("manifestSha256", group.ManifestSha256);
                writer.Array("members");
                foreach (var member in group.Members)
                {
                    writer.BeginObject();
                    writer.String("gridId", member.GridId);
                    writer.Vector("position", member.Position);
                    writer.Object("owner");
                    writer.String("kind", member.Owner == null ? "unknown" : member.Owner.Kind);
                    writer.String("id", member.Owner == null ? null : member.Owner.Id);
                    writer.String("source", member.Owner == null ? null : member.Owner.Source);
                    writer.EndObject();
                    writer.Bool("powered", member.Powered);
                    writer.Number("blocks", member.Blocks);
                    writer.Number("builtAtUnixMs", member.BuiltAtUnixMs);
                    writer.Number("lastActivityUnixMs", member.LastActivityUnixMs);
                    writer.Bool("occupied", member.Occupied);
                    writer.Bool("inTransfer", member.InTransfer);
                    // L2-24: written only when known, so older observations stay byte-identical.
                    if (member.EconomyStation.HasValue) writer.Bool("economyStation", member.EconomyStation);
                    // L2-26: for cleanup exemptions; written only when read.
                    if (member.FactionTags != null)
                    {
                        writer.Array("factionTags");
                        foreach (string tag in member.FactionTags) writer.String(null, tag);
                        writer.EndArray();
                    }

                    if (member.Name != null) writer.String("name", member.Name);
                    // L2-33: written only for a concealed grid, so other observations are unchanged.
                    if (member.Concealed.HasValue) writer.Bool("concealed", member.Concealed);
                    writer.EndObject();
                }
                writer.EndArray();
                writer.EndObject();
            }
            writer.EndArray();

            writer.Array("floatingItems");
            foreach (var item in Items)
            {
                writer.BeginObject();
                writer.String("id", item.Id);
                writer.String("subtype", item.Subtype);
                writer.Vector("position", item.Position);
                writer.Object("owner");
                writer.String("kind", item.Owner == null ? "unowned" : item.Owner.Kind);
                writer.String("id", item.Owner == null ? null : item.Owner.Id);
                writer.String("source", item.Owner == null ? null : item.Owner.Source);
                writer.EndObject();
                writer.Number("droppedAtUnixMs", item.DroppedAtUnixMs);
                writer.Number("lastActivityUnixMs", item.LastActivityUnixMs);
                writer.EndObject();
            }
            writer.EndArray();

            writer.Array("players");
            foreach (var player in Players)
            {
                writer.BeginObject();
                writer.String("id", player.Id);
                writer.Vector("position", player.Position);
                writer.EndObject();
            }
            writer.EndArray();

            writer.Array("archives");
            foreach (var archive in Archives)
            {
                writer.BeginObject();
                writer.String("subjectId", archive.SubjectId);
                writer.String("archiveId", archive.ArchiveId);
                writer.String("manifestSha256", archive.ManifestSha256);
                writer.Bool("verified", archive.Verified);
                writer.Number("archivedAtUnixMs", archive.ArchivedAtUnixMs);
                writer.EndObject();
            }
            writer.EndArray();
            writer.EndObject();

            writer.Array("providers");
            foreach (var provider in Providers)
            {
                writer.BeginObject();
                writer.String("id", provider.Id);
                writer.String("state", provider.State);
                writer.Number("observedAtUnixMs", provider.ObservedAtUnixMs);
                writer.String("detail", provider.Detail);
                writer.EndObject();
            }
            writer.EndArray();

            writer.Object("cost");
            writer.Number("gridsRead", Cost.GridsRead);
            writer.Number("blocksRead", Cost.BlocksRead);
            writer.Number("floatingItemsRead", Cost.FloatingItemsRead);
            writer.Number("playersRead", Cost.PlayersRead);
            writer.Number("zonesRead", Cost.ZonesRead);
            writer.Number("elapsedMs", Cost.ElapsedMs);
            writer.Object("limits");
            writer.Number("maxGrids", Cost.Limits.MaxGrids);
            writer.Number("maxBlocks", Cost.Limits.MaxBlocks);
            writer.Number("maxFloatingItems", Cost.Limits.MaxFloatingItems);
            writer.Number("maxPlayers", Cost.Limits.MaxPlayers);
            writer.EndObject();
            writer.Bool("truncated", Cost.Truncated);
            writer.Array("engineReads");
            foreach (var read in Cost.EngineReads)
            {
                writer.String(null, read);
            }
            writer.EndArray();
            writer.EndObject();

            writer.Array("unverified");
            foreach (var item in Unverified)
            {
                writer.String(null, item);
            }
            writer.EndArray();

            writer.EndObject();
            return writer.ToString();
        }
    }

    public sealed class CleanupObservationSource
    {
        public string NodeId;
        public string SessionId;
        public string WorldPath;
        public string WorldId;
        public string Engine;
        public string Plugin;
        public int ThreadId;
        public string ThreadName;
        public long ElapsedPlayTimeMs;
        public long SimulationFrame;
    }

    public sealed class CleanupSignal
    {
        public string Id;
        public string Source;
        public long? ObservedAtUnixMs;
        public long? StaleAfterMs;
    }

    public sealed class CleanupZone
    {
        public string Id;
        public string Provider;
        public string Kind;
        public double[] Center;
        public double RadiusM;
        public string Owner;
        public bool? Active;
    }

    public sealed class CleanupGroup
    {
        public string Id;
        public string ManifestSha256;
        public List<CleanupMember> Members = new List<CleanupMember>();
    }

    public sealed class CleanupMember
    {
        public string GridId;
        public double[] Position;
        public CleanupOwner Owner;
        public bool? Powered;
        public long? Blocks;
        public long? BuiltAtUnixMs;
        public long? LastActivityUnixMs;
        public bool? Occupied;
        public bool? InTransfer;
        /// <summary>L2-24: a Keen economy trade station (always held by cleanup). Null = not reported.</summary>
        public bool? EconomyStation;
        /// <summary>L2-26: the big owners' faction tags ([] = none). Null = not read (exemptions then hold).</summary>
        public List<string> FactionTags;
        /// <summary>L2-26: the grid's DisplayName. Null = not read (exemptions then hold).</summary>
        public string Name;
        /// <summary>L2-33: concealed (CONCEALMENT.md); Powered is then the snapshot from conceal time. Null = not concealed or not reported.</summary>
        public bool? Concealed;
    }

    public sealed class CleanupOwner
    {
        public string Kind;
        public string Id;
        public string Source;
    }

    public sealed class CleanupItem
    {
        public string Id;
        public string Subtype;
        public double[] Position;
        public CleanupOwner Owner;
        public long? DroppedAtUnixMs;
        public long? LastActivityUnixMs;
    }

    public sealed class CleanupPlayer
    {
        public string Id;
        public double[] Position;
    }

    public sealed class CleanupArchive
    {
        public string SubjectId;
        public string ArchiveId;
        public string ManifestSha256;
        public bool Verified;
        public long ArchivedAtUnixMs;
    }

    public sealed class CleanupProvider
    {
        public string Id;
        public string State;
        public long? ObservedAtUnixMs;
        public string Detail;
    }

    public sealed class CleanupCost
    {
        public long GridsRead;
        public long BlocksRead;
        public long FloatingItemsRead;
        public long PlayersRead;
        public long ZonesRead;
        public long ElapsedMs;
        public CleanupLimits Limits = new CleanupLimits();
        public bool Truncated;
        public List<string> EngineReads = new List<string>();
    }

    public sealed class CleanupLimits
    {
        public long MaxGrids = 128;
        public long MaxBlocks = 20000;
        public long MaxFloatingItems = 256;
        public long MaxPlayers = 64;
    }

    /// <summary>A small JSON writer with deterministic field order and exact names.</summary>
    internal sealed class JsonWriter
    {
        private readonly StringBuilder _text = new StringBuilder(8192);
        private readonly Stack<bool> _first = new Stack<bool>();

        public void BeginObject()
        {
            ValuePrefix();
            _text.Append('{');
            _first.Push(true);
        }

        public void BeginObject(string name)
        {
            StartValue(name);
            _text.Append('{');
            _first.Push(true);
        }

        public void Object(string name)
        {
            StartValue(name);
            _text.Append('{');
            _first.Push(true);
        }

        public void EndObject()
        {
            _text.Append('}');
            _first.Pop();
        }

        public void Array(string name)
        {
            StartValue(name);
            _text.Append('[');
            _first.Push(true);
        }

        public void EndArray()
        {
            _text.Append(']');
            _first.Pop();
        }

        public void String(string name, string value)
        {
            StartValue(name);
            if (value == null)
            {
                _text.Append("null");
            }
            else
            {
                _text.Append('"').Append(Escape(value)).Append('"');
            }
        }

        public void Number(string name, long value)
        {
            StartValue(name);
            _text.Append(value.ToString(CultureInfo.InvariantCulture));
        }

        public void Number(string name, long? value)
        {
            StartValue(name);
            if (value.HasValue)
            {
                _text.Append(value.Value.ToString(CultureInfo.InvariantCulture));
            }
            else
            {
                _text.Append("null");
            }
        }

        public void Number(string name, double value)
        {
            StartValue(name);
            _text.Append(value.ToString("R", CultureInfo.InvariantCulture));
        }

        public void Bool(string name, bool? value)
        {
            StartValue(name);
            _text.Append(!value.HasValue ? "null" : value.Value ? "true" : "false");
        }

        public void Vector(string name, double[] value)
        {
            StartValue(name);
            _text.Append('[');
            for (var i = 0; i < 3; i++)
            {
                if (i != 0)
                {
                    _text.Append(',');
                }
                _text.Append((value == null ? 0.0 : value[i]).ToString("R", CultureInfo.InvariantCulture));
            }
            _text.Append(']');
        }

        public override string ToString()
        {
            return _text.ToString();
        }

        private void StartValue(string name)
        {
            ValuePrefix();
            if (name != null)
            {
                _text.Append('"').Append(Escape(name)).Append("\":");
            }
        }

        private void ValuePrefix()
        {
            if (_first.Count == 0)
            {
                return;
            }
            if (!_first.Peek())
            {
                _text.Append(',');
            }
            _first.Pop();
            _first.Push(false);
        }

        private static string Escape(string value)
        {
            if (string.IsNullOrEmpty(value))
            {
                return string.Empty;
            }

            var escaped = new StringBuilder(value.Length + 8);
            foreach (var c in value)
            {
                switch (c)
                {
                    case '\\': escaped.Append("\\\\"); break;
                    case '"': escaped.Append("\\\""); break;
                    case '\b': escaped.Append("\\b"); break;
                    case '\f': escaped.Append("\\f"); break;
                    case '\n': escaped.Append("\\n"); break;
                    case '\r': escaped.Append("\\r"); break;
                    case '\t': escaped.Append("\\t"); break;
                    default:
                        if (c < 0x20)
                        {
                            escaped.Append("\\u").Append(((int)c).ToString("x4", CultureInfo.InvariantCulture));
                        }
                        else
                        {
                            escaped.Append(c);
                        }
                        break;
                }
            }
            return escaped.ToString();
        }
    }
}

using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;
using Heimdall.Native.Probe;

/// <summary>
/// Offline proof that the shipped C# observation contract reads the shared
/// fixture, re-encodes it with the producer's own writer, and preserves every
/// field the Rust consumer requires. No engine and no server are needed.
/// </summary>
internal static class HeimdallCleanupObservationTests
{
    private static int _failures;
    private static readonly List<string> Lines = new List<string>();

    private static void Check(string name, bool condition, string detail)
    {
        if (!condition)
        {
            _failures++;
        }
        Lines.Add((condition ? "pass " : "fail ") + name +
            (string.IsNullOrEmpty(detail) ? string.Empty : " detail=" + detail));
    }

    private static IDictionary<string, object> Dict(object value)
    {
        return value as IDictionary<string, object>;
    }

    private static object[] Array(object value)
    {
        var list = value as System.Collections.IList;
        if (list == null)
        {
            return null;
        }
        var result = new object[list.Count];
        list.CopyTo(result, 0);
        return result;
    }

    private static string Text(IDictionary<string, object> data, string key)
    {
        object value;
        return data.TryGetValue(key, out value) && value != null
            ? Convert.ToString(value, CultureInfo.InvariantCulture)
            : null;
    }

    private static long Number(IDictionary<string, object> data, string key)
    {
        object value;
        return data.TryGetValue(key, out value) && value != null
            ? Convert.ToInt64(value, CultureInfo.InvariantCulture)
            : 0;
    }

    private static long? NullableNumber(IDictionary<string, object> data, string key)
    {
        object value;
        return data.TryGetValue(key, out value) && value != null
            ? (long?)Convert.ToInt64(value, CultureInfo.InvariantCulture)
            : null;
    }

    private static bool Bool(IDictionary<string, object> data, string key)
    {
        object value;
        return data.TryGetValue(key, out value) && value != null &&
            Convert.ToBoolean(value, CultureInfo.InvariantCulture);
    }

    private static bool? NullableBool(IDictionary<string, object> data, string key)
    {
        object value;
        return data.TryGetValue(key, out value) && value != null
            ? (bool?)Convert.ToBoolean(value, CultureInfo.InvariantCulture)
            : null;
    }

    private static double[] Vector(IDictionary<string, object> data, string key)
    {
        object value;
        if (!data.TryGetValue(key, out value))
        {
            return new[] { 0.0, 0.0, 0.0 };
        }
        var array = Array(value);
        if (array == null || array.Length != 3)
        {
            return new[] { 0.0, 0.0, 0.0 };
        }
        return new[]
        {
            Convert.ToDouble(array[0], CultureInfo.InvariantCulture),
            Convert.ToDouble(array[1], CultureInfo.InvariantCulture),
            Convert.ToDouble(array[2], CultureInfo.InvariantCulture)
        };
    }

    private static CleanupOwner Owner(IDictionary<string, object> data)
    {
        var owner = Dict(data["owner"]);
        return owner == null
            ? new CleanupOwner { Kind = "unknown", Id = null, Source = null }
            : new CleanupOwner
            {
                Kind = Text(owner, "kind"),
                Id = Text(owner, "id"),
                Source = Text(owner, "source")
            };
    }

    private static CleanupObservation Parse(IDictionary<string, object> data)
    {
        var source = Dict(data["source"]);
        var snapshot = Dict(data["snapshot"]);
        var cost = Dict(data["cost"]);
        var limits = Dict(cost["limits"]);
        var observation = new CleanupObservation
        {
            ClusterId = Text(data, "clusterId"),
            FreshForMs = Number(data, "freshForMs"),
            CapturedAtUnixMs = Number(snapshot, "capturedAtUnixMs"),
            Source = new CleanupObservationSource
            {
                NodeId = Text(source, "nodeId"),
                SessionId = Text(source, "sessionId"),
                WorldPath = Text(source, "worldPath"),
                WorldId = Text(source, "worldId"),
                Engine = Text(source, "engine"),
                Plugin = Text(source, "plugin"),
                ThreadId = (int)Number(source, "threadId"),
                ThreadName = Text(source, "threadName"),
                ElapsedPlayTimeMs = Number(source, "elapsedPlayTimeMs"),
                SimulationFrame = Number(source, "simulationFrame")
            },
            Cost = new CleanupCost
            {
                GridsRead = Number(cost, "gridsRead"),
                BlocksRead = Number(cost, "blocksRead"),
                FloatingItemsRead = Number(cost, "floatingItemsRead"),
                PlayersRead = Number(cost, "playersRead"),
                ZonesRead = Number(cost, "zonesRead"),
                ElapsedMs = Number(cost, "elapsedMs"),
                Truncated = Bool(cost, "truncated"),
                Limits = new CleanupLimits
                {
                    MaxGrids = Number(limits, "maxGrids"),
                    MaxBlocks = Number(limits, "maxBlocks"),
                    MaxFloatingItems = Number(limits, "maxFloatingItems"),
                    MaxPlayers = Number(limits, "maxPlayers")
                }
            }
        };

        foreach (var item in Array(data["unverified"]) ?? new object[0])
        {
            observation.Unverified.Add(Convert.ToString(item, CultureInfo.InvariantCulture));
        }
        foreach (var item in Array(cost["engineReads"]) ?? new object[0])
        {
            observation.Cost.EngineReads.Add(Convert.ToString(item, CultureInfo.InvariantCulture));
        }
        foreach (var item in Array(data["providers"]) ?? new object[0])
        {
            var provider = Dict(item);
            observation.Providers.Add(new CleanupProvider
            {
                Id = Text(provider, "id"),
                State = Text(provider, "state"),
                ObservedAtUnixMs = NullableNumber(provider, "observedAtUnixMs"),
                Detail = Text(provider, "detail")
            });
        }
        foreach (var item in Array(snapshot["signals"]) ?? new object[0])
        {
            var signal = Dict(item);
            observation.Signals.Add(new CleanupSignal
            {
                Id = Text(signal, "id"),
                Source = Text(signal, "source"),
                ObservedAtUnixMs = NullableNumber(signal, "observedAtUnixMs"),
                StaleAfterMs = NullableNumber(signal, "staleAfterMs")
            });
        }
        foreach (var item in Array(snapshot["zones"]) ?? new object[0])
        {
            var zone = Dict(item);
            observation.Zones.Add(new CleanupZone
            {
                Id = Text(zone, "id"),
                Provider = Text(zone, "provider"),
                Kind = Text(zone, "kind"),
                Center = Vector(zone, "center"),
                RadiusM = Convert.ToDouble(zone["radiusM"], CultureInfo.InvariantCulture),
                Owner = Text(zone, "owner"),
                Active = NullableBool(zone, "active")
            });
        }
        foreach (var item in Array(snapshot["gridGroups"]) ?? new object[0])
        {
            var group = Dict(item);
            var parsed = new CleanupGroup
            {
                Id = Text(group, "id"),
                ManifestSha256 = Text(group, "manifestSha256")
            };
            foreach (var memberValue in Array(group["members"]) ?? new object[0])
            {
                var member = Dict(memberValue);
                parsed.Members.Add(new CleanupMember
                {
                    GridId = Text(member, "gridId"),
                    Position = Vector(member, "position"),
                    Owner = Owner(member),
                    Powered = NullableBool(member, "powered"),
                    Blocks = NullableNumber(member, "blocks"),
                    BuiltAtUnixMs = NullableNumber(member, "builtAtUnixMs"),
                    LastActivityUnixMs = NullableNumber(member, "lastActivityUnixMs"),
                    Occupied = NullableBool(member, "occupied"),
                    InTransfer = NullableBool(member, "inTransfer"),
                    EconomyStation = NullableBool(member, "economyStation")
                });
            }
            observation.Groups.Add(parsed);
        }
        foreach (var item in Array(snapshot["floatingItems"]) ?? new object[0])
        {
            var floating = Dict(item);
            observation.Items.Add(new CleanupItem
            {
                Id = Text(floating, "id"),
                Subtype = Text(floating, "subtype"),
                Position = Vector(floating, "position"),
                Owner = Owner(floating),
                DroppedAtUnixMs = NullableNumber(floating, "droppedAtUnixMs"),
                LastActivityUnixMs = NullableNumber(floating, "lastActivityUnixMs")
            });
        }
        foreach (var item in Array(snapshot["players"]) ?? new object[0])
        {
            var player = Dict(item);
            observation.Players.Add(new CleanupPlayer
            {
                Id = Text(player, "id"),
                Position = Vector(player, "position")
            });
        }
        foreach (var item in Array(snapshot["archives"]) ?? new object[0])
        {
            var archive = Dict(item);
            observation.Archives.Add(new CleanupArchive
            {
                SubjectId = Text(archive, "subjectId"),
                ArchiveId = Text(archive, "archiveId"),
                ManifestSha256 = Text(archive, "manifestSha256"),
                Verified = Bool(archive, "verified"),
                ArchivedAtUnixMs = Number(archive, "archivedAtUnixMs")
            });
        }

        return observation;
    }

    private static int Main(string[] args)
    {
        if (args.Length < 2)
        {
            Console.WriteLine("usage: HeimdallCleanupObservationTests <fixture.json> <summary.json>");
            return 2;
        }

        var fixturePath = args[0];
        var summaryPath = args[1];
        if (!File.Exists(fixturePath))
        {
            Console.WriteLine("fixture missing: " + fixturePath);
            return 2;
        }

        var serializer = new JavaScriptSerializer();
        var fixture = serializer.Deserialize<Dictionary<string, object>>(File.ReadAllText(fixturePath));
        Check("contract-name", Text(fixture, "contract") == CleanupObservationContract.Name, Text(fixture, "contract"));
        Check("schema-version", Number(fixture, "schemaVersion") == 1, Text(fixture, "schemaVersion"));
        var source = Dict(fixture["source"]);
        Check("source-node", !string.IsNullOrEmpty(Text(source, "nodeId")), Text(source, "nodeId"));
        Check("source-session", !string.IsNullOrEmpty(Text(source, "sessionId")), Text(source, "sessionId"));
        Check("source-thread", Number(source, "threadId") == 1, Text(source, "threadId"));

        var snapshot = Dict(fixture["snapshot"]);
        Check("snapshot-time", Number(snapshot, "capturedAtUnixMs") > 0, Text(snapshot, "capturedAtUnixMs"));
        Check("snapshot-cluster-binds", Text(fixture, "clusterId") == Text(snapshot, "clusterId"), Text(snapshot, "clusterId"));
        var groups = Array(snapshot["gridGroups"]);
        Check("connected-group-present", groups != null && groups.Length >= 3, groups == null ? "null" : groups.Length.ToString(CultureInfo.InvariantCulture));
        var connected = groups == null ? null : Dict(groups[0]);
        var members = connected == null ? null : Array(connected["members"]);
        Check("connected-group-has-two-members", members != null && members.Length == 2, members == null ? "null" : members.Length.ToString(CultureInfo.InvariantCulture));

        var providers = Array(fixture["providers"]);
        var beacon = providers == null || providers.Length == 0 ? null : Dict(providers[0]);
        Check("scrap-beacon-unavailable", beacon != null && Text(beacon, "id") == "scrapyard-scrap-beacon" && Text(beacon, "state") == "unavailable", beacon == null ? "null" : Text(beacon, "state"));

        var observation = Parse(fixture);
        var reencoded = observation.ToJson();
        var reencodedPath = Path.Combine(Path.GetDirectoryName(summaryPath), "cleanup-observation.reencoded.json");
        File.WriteAllText(reencodedPath, reencoded, new UTF8Encoding(false));
        var round = serializer.Deserialize<Dictionary<string, object>>(reencoded);
        Check("writer-contract", Text(round, "contract") == CleanupObservationContract.Name, Text(round, "contract"));
        Check("writer-schema", Number(round, "schemaVersion") == 1, Text(round, "schemaVersion"));
        Check("writer-time", Number(Dict(round["snapshot"]), "capturedAtUnixMs") == observation.CapturedAtUnixMs, Text(Dict(round["snapshot"]), "capturedAtUnixMs"));
        Check("writer-node", Text(Dict(round["source"]), "nodeId") == "node-a", Text(Dict(round["source"]), "nodeId"));
        Check("writer-groups", (Array(Dict(round["snapshot"])["gridGroups"]) ?? new object[0]).Length == observation.Groups.Count, observation.Groups.Count.ToString(CultureInfo.InvariantCulture));
        Check("writer-cost-limits", Number(Dict(Dict(round["cost"])["limits"]), "maxGrids") == observation.Cost.Limits.MaxGrids, Text(Dict(Dict(round["cost"])["limits"]), "maxGrids"));
        var roundProviders = Array(round["providers"]);
        var roundBeacon = roundProviders == null || roundProviders.Length == 0 ? null : Dict(roundProviders[0]);
        Check("writer-provider", roundBeacon != null && Text(roundBeacon, "state") == "unavailable", roundBeacon == null ? "null" : Text(roundBeacon, "state"));

        // L2-24: economyStation is written only when known, so older observations are unchanged.
        Check("l2-24-station-flag-absent-when-unknown", !reencoded.Contains("economyStation"), null);
        observation.Groups[0].Members[0].EconomyStation = true;
        var flagged = Dict(new JavaScriptSerializer().DeserializeObject(observation.ToJson()));
        var flaggedMember = Dict(Array(Dict(Array(Dict(flagged["snapshot"])["gridGroups"])[0])["members"])[0]);
        Check("l2-24-station-flag-written", NullableBool(flaggedMember, "economyStation") == true, Text(flaggedMember, "economyStation"));

        using (var stream = File.Create(summaryPath))
        {
            var summary = new Dictionary<string, object>
            {
                { "checks", Lines.Count },
                { "failures", _failures },
                { "result", _failures == 0 ? "pass" : "fail" },
                { "lines", Lines.ToArray() }
            };
            var json = new JavaScriptSerializer().Serialize(summary);
            var bytes = Encoding.UTF8.GetBytes(json);
            stream.Write(bytes, 0, bytes.Length);
        }

        foreach (var line in Lines)
        {
            Console.WriteLine(line);
        }
        return _failures == 0 ? 0 : 1;
    }
}

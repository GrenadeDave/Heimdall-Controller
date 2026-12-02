using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;
using Heimdall.Native.Probe;

/// <summary>
/// F19 offline preflight for the C# observation contract. It reads the
/// disposable F19 fixtures, checks the identity/truncation/provider fields the
/// Rust consumer requires, and re-encodes each one with the shipped writer so a
/// producer/consumer mismatch is visible before any live run.
/// </summary>
internal static class HeimdallCleanupObservationF19Tests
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
                    InTransfer = NullableBool(member, "inTransfer")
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

    private static IDictionary<string, object> RoundTrip(
        JavaScriptSerializer serializer,
        IDictionary<string, object> fixture,
        string outputPath)
    {
        var observation = Parse(fixture);
        var reencoded = observation.ToJson();
        File.WriteAllText(outputPath, reencoded, new UTF8Encoding(false));
        return serializer.Deserialize<Dictionary<string, object>>(reencoded);
    }

    private static void CheckScenario(string label, IDictionary<string, object> round)
    {
        Check(label + "-round-contract",
            Text(round, "contract") == CleanupObservationContract.Name,
            Text(round, "contract"));
        Check(label + "-round-schema", Number(round, "schemaVersion") == 1,
            Text(round, "schemaVersion"));
    }

    private static int Main(string[] args)
    {
        if (args.Length < 3)
        {
            Console.WriteLine("usage: HeimdallCleanupObservationF19Tests <observation.json> <truncated.json> <summary.json>");
            return 2;
        }

        var observationPath = args[0];
        var truncatedPath = args[1];
        var summaryPath = args[2];
        if (!File.Exists(observationPath) || !File.Exists(truncatedPath))
        {
            Console.WriteLine("fixture missing");
            return 2;
        }

        var serializer = new JavaScriptSerializer();
        var fixture = serializer.Deserialize<Dictionary<string, object>>(File.ReadAllText(observationPath));
        var snapshot = Dict(fixture["snapshot"]);
        var source = Dict(fixture["source"]);
        var cost = Dict(fixture["cost"]);
        var limits = Dict(cost["limits"]);
        var providers = Array(fixture["providers"]);
        var beacon = providers == null || providers.Length == 0 ? null : Dict(providers[0]);
        var groups = Array(snapshot["gridGroups"]);

        Check("contract-name", Text(fixture, "contract") == CleanupObservationContract.Name,
            Text(fixture, "contract"));
        Check("schema-version", Number(fixture, "schemaVersion") == 1,
            Text(fixture, "schemaVersion"));
        Check("identity-node", Text(source, "nodeId") == "node-f19", Text(source, "nodeId"));
        Check("identity-session", Text(source, "sessionId") == "session-f19-preflight",
            Text(source, "sessionId"));
        Check("identity-world", Text(source, "worldId") == "00000000-0000-0000-0000-000000000019",
            Text(source, "worldId"));
        Check("identity-thread", Number(source, "threadId") == 1, Text(source, "threadId"));
        Check("identity-frame", Number(source, "simulationFrame") == 300, Text(source, "simulationFrame"));
        Check("identity-cluster", Text(fixture, "clusterId") == Text(snapshot, "clusterId"),
            Text(snapshot, "clusterId"));
        Check("identity-captured", Number(snapshot, "capturedAtUnixMs") == 1760100000000L,
            Text(snapshot, "capturedAtUnixMs"));

        Check("scene-groups", groups != null && groups.Length == 7,
            groups == null ? "null" : groups.Length.ToString(CultureInfo.InvariantCulture));
        var connected = groups == null || groups.Length == 0 ? null : Dict(groups[0]);
        var members = connected == null ? null : Array(connected["members"]);
        Check("scene-connected-two-members", members != null && members.Length == 2,
            members == null ? "null" : members.Length.ToString(CultureInfo.InvariantCulture));
        var connectedSecond = members == null || members.Length < 2 ? null : Dict(members[1]);
        Check("scene-connected-member-occupied",
            connectedSecond != null && NullableBool(connectedSecond, "occupied") == true,
            connectedSecond == null ? "null" : Text(connectedSecond, "occupied"));
        var unknownGroup = groups == null || groups.Length < 5 ? null : Dict(groups[4]);
        var unknownMembers = unknownGroup == null ? null : Array(unknownGroup["members"]);
        var unknownMember = unknownMembers == null || unknownMembers.Length == 0 ? null : Dict(unknownMembers[0]);
        Check("scene-unknown-occupancy-preserved",
            unknownMember != null && NullableBool(unknownMember, "occupied") == null,
            unknownMember == null ? "null" : "missing-null");
        var items = Array(snapshot["floatingItems"]);
        Check("scene-items", items != null && items.Length == 3,
            items == null ? "null" : items.Length.ToString(CultureInfo.InvariantCulture));
        var players = Array(snapshot["players"]);
        Check("scene-players", players != null && players.Length == 1,
            players == null ? "null" : players.Length.ToString(CultureInfo.InvariantCulture));
        Check("scene-provider-unavailable",
            beacon != null && Text(beacon, "id") == "scrapyard-scrap-beacon" &&
            Text(beacon, "state") == "unavailable",
            beacon == null ? "null" : Text(beacon, "state"));

        Check("cost-grids", Number(cost, "gridsRead") == 8, Text(cost, "gridsRead"));
        Check("cost-blocks", Number(cost, "blocksRead") == 480, Text(cost, "blocksRead"));
        Check("cost-items", Number(cost, "floatingItemsRead") == 3, Text(cost, "floatingItemsRead"));
        Check("cost-players", Number(cost, "playersRead") == 1, Text(cost, "playersRead"));
        Check("cost-not-truncated", !Bool(cost, "truncated"), "truncated");
        Check("cost-limit-grids", Number(limits, "maxGrids") == 128, Text(limits, "maxGrids"));
        Check("cost-limit-blocks", Number(limits, "maxBlocks") == 20000, Text(limits, "maxBlocks"));
        Check("engine-read-count", (Array(cost["engineReads"]) ?? new object[0]).Length == 8,
            (Array(cost["engineReads"]) ?? new object[0]).Length.ToString(CultureInfo.InvariantCulture));
        Check("unverified-count", (Array(fixture["unverified"]) ?? new object[0]).Length == 7,
            (Array(fixture["unverified"]) ?? new object[0]).Length.ToString(CultureInfo.InvariantCulture));

        var round = RoundTrip(serializer, fixture,
            Path.Combine(Path.GetDirectoryName(summaryPath), "cleanup-observation.f19.reencoded.json"));
        CheckScenario("f19", round);
        var roundSnapshot = Dict(round["snapshot"]);
        var roundSource = Dict(round["source"]);
        Check("f19-round-session", Text(roundSource, "sessionId") == "session-f19-preflight",
            Text(roundSource, "sessionId"));
        Check("f19-round-captured",
            Number(roundSnapshot, "capturedAtUnixMs") == 1760100000000L,
            Text(roundSnapshot, "capturedAtUnixMs"));
        var roundGroups = Array(roundSnapshot["gridGroups"]);
        Check("f19-round-groups", roundGroups != null && roundGroups.Length == 7,
            roundGroups == null ? "null" : roundGroups.Length.ToString(CultureInfo.InvariantCulture));
        var roundUnknown = roundGroups == null || roundGroups.Length < 5 ? null : Dict(roundGroups[4]);
        var roundUnknownMembers = roundUnknown == null ? null : Array(roundUnknown["members"]);
        var roundUnknownMember = roundUnknownMembers == null || roundUnknownMembers.Length == 0
            ? null
            : Dict(roundUnknownMembers[0]);
        Check("f19-round-unknown-occupancy",
            roundUnknownMember != null && NullableBool(roundUnknownMember, "occupied") == null,
            roundUnknownMember == null ? "null" : "not-null");
        var roundItems = Array(roundSnapshot["floatingItems"]);
        var roundFirstItem = roundItems == null || roundItems.Length == 0 ? null : Dict(roundItems[0]);
        Check("f19-round-item-subtype",
            roundFirstItem != null && Text(roundFirstItem, "subtype") == "Stone",
            roundFirstItem == null ? "null" : Text(roundFirstItem, "subtype"));
        var roundProviders = Array(round["providers"]);
        var roundBeacon = roundProviders == null || roundProviders.Length == 0 ? null : Dict(roundProviders[0]);
        Check("f19-round-provider",
            roundBeacon != null && Text(roundBeacon, "state") == "unavailable",
            roundBeacon == null ? "null" : Text(roundBeacon, "state"));

        var truncated = serializer.Deserialize<Dictionary<string, object>>(File.ReadAllText(truncatedPath));
        var truncatedSource = Dict(truncated["source"]);
        var truncatedSnapshot = Dict(truncated["snapshot"]);
        var truncatedCost = Dict(truncated["cost"]);
        var truncatedLimits = Dict(truncatedCost["limits"]);
        var truncatedGroups = Array(truncatedSnapshot["gridGroups"]);
        var truncatedGroup = truncatedGroups == null || truncatedGroups.Length == 0 ? null : Dict(truncatedGroups[0]);
        var truncatedMembers = truncatedGroup == null ? null : Array(truncatedGroup["members"]);
        var truncatedMember = truncatedMembers == null || truncatedMembers.Length == 0
            ? null
            : Dict(truncatedMembers[0]);

        Check("truncated-session", Text(truncatedSource, "sessionId") == "session-f19-truncated",
            Text(truncatedSource, "sessionId"));
        Check("truncated-frame", Number(truncatedSource, "simulationFrame") == 360,
            Text(truncatedSource, "simulationFrame"));
        Check("truncated-cost", Bool(truncatedCost, "truncated"), "truncated");
        Check("truncated-budget",
            Number(truncatedCost, "blocksRead") == Number(truncatedLimits, "maxBlocks") &&
            Number(truncatedLimits, "maxBlocks") == 20000,
            Text(truncatedCost, "blocksRead"));
        Check("truncated-blocks-declared",
            truncatedMember != null && NullableNumber(truncatedMember, "blocks") == 300,
            truncatedMember == null ? "null" : Text(truncatedMember, "blocks"));
        Check("truncated-power-unknown",
            truncatedMember != null && NullableBool(truncatedMember, "powered") == null,
            truncatedMember == null ? "null" : "not-null");
        Check("truncated-occupancy-unknown",
            truncatedMember != null && NullableBool(truncatedMember, "occupied") == null,
            truncatedMember == null ? "null" : "not-null");

        var truncatedRound = RoundTrip(serializer, truncated,
            Path.Combine(Path.GetDirectoryName(summaryPath), "cleanup-observation.f19-truncated.reencoded.json"));
        CheckScenario("truncated", truncatedRound);
        var truncatedRoundCost = Dict(truncatedRound["cost"]);
        var truncatedRoundSnapshot = Dict(truncatedRound["snapshot"]);
        var truncatedRoundGroups = Array(truncatedRoundSnapshot["gridGroups"]);
        var truncatedRoundGroup = truncatedRoundGroups == null || truncatedRoundGroups.Length == 0
            ? null
            : Dict(truncatedRoundGroups[0]);
        var truncatedRoundMembers = truncatedRoundGroup == null ? null : Array(truncatedRoundGroup["members"]);
        var truncatedRoundMember = truncatedRoundMembers == null || truncatedRoundMembers.Length == 0
            ? null
            : Dict(truncatedRoundMembers[0]);
        Check("truncated-round-cost", Bool(truncatedRoundCost, "truncated"), "truncated");
        Check("truncated-round-blocks",
            truncatedRoundMember != null && NullableNumber(truncatedRoundMember, "blocks") == 300,
            truncatedRoundMember == null ? "null" : Text(truncatedRoundMember, "blocks"));
        Check("truncated-round-power-null",
            truncatedRoundMember != null && NullableBool(truncatedRoundMember, "powered") == null,
            truncatedRoundMember == null ? "null" : "not-null");
        Check("truncated-round-occupancy-null",
            truncatedRoundMember != null && NullableBool(truncatedRoundMember, "occupied") == null,
            truncatedRoundMember == null ? "null" : "not-null");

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

using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Security.Cryptography;
using System.Text;
using System.Web.Script.Serialization;
using Heimdall.Native.Destination;
using Heimdall.Native.Fence;
using Heimdall.Native.Shared.Engine;

/// <summary>
/// Offline proof for the L1 slice B destination bridge client. It compiles the
/// shipped engine-free sources (StagingFiles, ActivationGrant, BridgeCredential,
/// TransferWire, BridgeClient, DestinationWorker) and checks:
///  - every heimdall.transfer-command.v1 request built in C# equals the
///    cross-language fixture the Rust Controller decodes;
///  - bridge-file parsing, deterministic request IDs, retry rules;
///  - with --controller: the worker against the real Rust Controller binary
///    (enroll, activate, grant read, durable claim, save receipt, acknowledge,
///    lost-reply replay after a restart, stale session).
/// </summary>
internal static class BridgeClientTests
{
    private static int _failures;
    private static readonly List<string> Lines = new List<string>();
    private static readonly JavaScriptSerializer Json = new JavaScriptSerializer();

    private static void Check(string name, bool condition, string detail)
    {
        if (!condition)
        {
            _failures++;
        }

        Lines.Add((condition ? "pass " : "fail ") + name +
                  (string.IsNullOrEmpty(detail) ? string.Empty : " detail=" + detail));
    }

    private static string Text(object data, string key)
    {
        var map = data as IDictionary<string, object>;
        object value;
        return map != null && map.TryGetValue(key, out value) && value != null
            ? Convert.ToString(value, CultureInfo.InvariantCulture)
            : string.Empty;
    }

    private static object Child(object data, string key)
    {
        var map = data as IDictionary<string, object>;
        object value;
        return map != null && map.TryGetValue(key, out value) ? value : null;
    }

    /// <summary>Structural JSON equality: same keys, same leaves (as invariant strings).</summary>
    private static bool Same(object left, object right, string path, List<string> diffs)
    {
        var leftMap = left as IDictionary<string, object>;
        var rightMap = right as IDictionary<string, object>;
        if (leftMap != null || rightMap != null)
        {
            if (leftMap == null || rightMap == null)
            {
                diffs.Add(path + ": object vs value");
                return false;
            }

            var same = leftMap.Count == rightMap.Count;
            if (!same)
            {
                diffs.Add(path + ": key count " + leftMap.Count + " vs " + rightMap.Count);
            }

            foreach (var pair in leftMap)
            {
                object other;
                if (!rightMap.TryGetValue(pair.Key, out other))
                {
                    diffs.Add(path + "." + pair.Key + ": missing");
                    same = false;
                    continue;
                }

                same &= Same(pair.Value, other, path + "." + pair.Key, diffs);
            }

            return same;
        }

        var leftList = left as IList;
        var rightList = right as IList;
        if (leftList != null || rightList != null)
        {
            if (leftList == null || rightList == null || leftList.Count != rightList.Count)
            {
                diffs.Add(path + ": list shape");
                return false;
            }

            var same = true;
            for (var index = 0; index < leftList.Count; index++)
            {
                same &= Same(leftList[index], rightList[index], path + "[" + index + "]", diffs);
            }

            return same;
        }

        var a = Convert.ToString(left, CultureInfo.InvariantCulture);
        var b = Convert.ToString(right, CultureInfo.InvariantCulture);
        var types = (left is string) == (right is string);
        if (a != b || !types)
        {
            diffs.Add(path + ": " + a + " vs " + b);
            return false;
        }

        return true;
    }

    private static object RoundTrip(Dictionary<string, object> built)
    {
        return Json.DeserializeObject(Json.Serialize(built));
    }

    private static WireProposal ProposalFrom(object inputs)
    {
        var source = Child(inputs, "source");
        var destination = Child(inputs, "destination");
        return new WireProposal
        {
            Cluster = Text(inputs, "cluster"),
            LogicalGrid = Text(inputs, "logicalGrid"),
            Origin = Text(inputs, "origin"),
            Sequence = Text(inputs, "sequence"),
            Attempt = Text(inputs, "attempt"),
            SourceNode = Text(source, "node"),
            SourceWorld = Text(source, "world"),
            SourceSession = Text(source, "session"),
            SourceLocalEntity = Text(inputs, "sourceLocalEntity"),
            DestinationNode = Text(destination, "node"),
            DestinationWorld = Text(destination, "world"),
            DestinationSession = Text(destination, "session"),
            ExpectedEpoch = Text(inputs, "expectedEpoch")
        };
    }

    private static Dictionary<string, object> ReplicaFrom(object replica)
    {
        return TransferWire.Replica(Text(replica, "node"), Text(replica, "world"), Text(replica, "session"), Text(replica, "localEntity"));
    }

    private static void FixtureParity(string fixturePath)
    {
        var fixture = Json.DeserializeObject(File.ReadAllText(fixturePath));
        var inputs = Child(fixture, "inputs");
        var requests = Child(fixture, "requests");
        var proposal = ProposalFrom(inputs);
        var bodies = new Dictionary<string, Dictionary<string, object>>
        {
            { "register", TransferWire.Register(Text(inputs, "ownerNode"), Text(inputs, "ownerEpoch")) },
            { "propose", TransferWire.ProposalOnly(proposal) },
            { "fence", TransferWire.ProposalOnly(proposal) },
            { "stage", TransferWire.Stage(proposal, Text(inputs, "payloadSha256"), Text(inputs, "structuralSha256"), Text(inputs, "payloadHex")) },
            { "grant", TransferWire.ProposalOnly(proposal) },
            { "activate", TransferWire.ProposalOnly(proposal) },
            { "hold", TransferWire.Hold(proposal, Text(inputs, "holdReason")) },
            {
                "acknowledge", TransferWire.Acknowledge(
                    proposal,
                    ReplicaFrom(Child(inputs, "saveReplica")),
                    Text(inputs, "saveGeneration"),
                    Text(inputs, "payloadSha256"),
                    Text(inputs, "structuralSha256"))
            },
            {
                "retire", TransferWire.Retire(
                    proposal,
                    ReplicaFrom(Child(inputs, "removedReplica")),
                    Text(inputs, "cleanupGeneration"),
                    Text(inputs, "checkpointSha256"))
            }
        };
        foreach (var pair in bodies)
        {
            var expected = Child(requests, pair.Key);
            long revision;
            long.TryParse(Text(expected, "expectedRevision"), out revision);
            var built = TransferWire.Request(Text(expected, "requestId"), revision, pair.Key, pair.Value);
            var diffs = new List<string>();
            var same = Same(RoundTrip(built), expected, pair.Key, diffs);
            Check("fixture-" + pair.Key, same, string.Join("; ", diffs.ToArray()));
        }

        Check(
            "fixture-attempt-key",
            proposal.AttemptKey == ActivationGrant.AttemptSchema + ":" + Text(inputs, "cluster") + ":alpha:" +
            Text(inputs, "sequence") + ":" + Text(inputs, "attempt"),
            proposal.AttemptKey);
    }

    private static string Credential(string controller, string node, string world, string session, string token)
    {
        return Json.Serialize(new Dictionary<string, object>
        {
            { "schema", BridgeCredential.SchemaName },
            { "controller", controller },
            { "cluster", "00000000000000000000000000000001" },
            { "node", node },
            { "world", world },
            { "session", session },
            { "sequence", "1" },
            { "credential", token }
        });
    }

    private static void CredentialParsing()
    {
        var token = new string('a', 64);
        var world = "00000000000000000000000000000006";
        var session = "00000000000000000000000000000010";
        string reason;
        var parsed = BridgeCredential.Parse(Credential("http://127.0.0.1:27150", "alpha", world, session, token), out reason);
        Check("credential-valid", parsed != null && parsed.Node == "alpha" && parsed.AuthorizationHeader == "Bearer " + token, reason);
        parsed = BridgeCredential.Parse(Credential("http://attacker.example:80", "alpha", world, session, token), out reason);
        Check("credential-non-loopback-refused", parsed == null && reason == BridgeCredential.ReasonController, reason);
        parsed = BridgeCredential.Parse(Credential("https://127.0.0.1:27150", "alpha", world, session, token), out reason);
        Check("credential-https-scheme-refused", parsed == null && reason == BridgeCredential.ReasonController, reason);
        parsed = BridgeCredential.Parse(Credential("http://127.0.0.1:27150", "Alpha", world, session, token), out reason);
        Check("credential-uppercase-node-refused", parsed == null && reason == BridgeCredential.ReasonField, reason);
        parsed = BridgeCredential.Parse(Credential("http://127.0.0.1:27150", "alpha", "00", session, token), out reason);
        Check("credential-short-world-refused", parsed == null && reason == BridgeCredential.ReasonField, reason);
        parsed = BridgeCredential.Parse(Credential("http://127.0.0.1:27150", "alpha", world, new string('0', 32), token), out reason);
        Check("credential-zero-session-refused", parsed == null && reason == BridgeCredential.ReasonField, reason);
        var extra = Json.Deserialize<Dictionary<string, object>>(Credential("http://127.0.0.1:27150", "alpha", world, session, token));
        extra["operatorToken"] = "x";
        parsed = BridgeCredential.Parse(Json.Serialize(extra), out reason);
        Check("credential-extra-field-refused", parsed == null && reason == BridgeCredential.ReasonField, reason);
        parsed = BridgeCredential.Load(Path.Combine(Path.GetTempPath(), "heimdall-no-such-bridge.json"), out reason);
        Check("credential-missing-file", parsed == null && reason == BridgeCredential.ReasonMissing, reason);
    }

    private static void RequestIds()
    {
        var a = TransferWire.RequestId("acknowledge", "attempt", "session", "900", "1");
        var b = TransferWire.RequestId("acknowledge", "attempt", "session", "900", "1");
        var c = TransferWire.RequestId("acknowledge", "attempt", "session", "900", "2");
        var d = TransferWire.RequestId("activate", "attempt", "session", "900", "1");
        Check("request-id-deterministic", a == b && TransferWire.IsHexId(a), a);
        Check("request-id-depends-on-evidence", a != c && a != d, c + " " + d);
    }

    private static void GrantProjection(string fixtureDirectory)
    {
        var fixture = Json.DeserializeObject(File.ReadAllText(Path.Combine(fixtureDirectory, "activation-grant.fixture.json")));
        var grant = ActivationGrant.FromDictionary(Child(fixture, "grant") as IDictionary<string, object>);
        string reason;
        var proposal = TransferWire.ProposalFromGrant(grant, out reason);
        Check(
            "grant-rebuilds-proposal",
            proposal != null && proposal.AttemptKey == grant.AttemptKey && proposal.SourceLocalEntity == grant.SourceLocalEntity &&
            proposal.DestinationSession == grant.DestinationSession,
            reason);
        Check("grant-expected-epoch-is-owner-minus-one", proposal != null && proposal.ExpectedEpoch == "3", proposal == null ? null : proposal.ExpectedEpoch);
        grant.AttemptKey = "heimdall-attempt.v1:bad";
        Check("grant-bad-attempt-refused", TransferWire.ProposalFromGrant(grant, out reason) == null, reason);
    }

    private sealed class ScriptedTransport : IBridgeTransport
    {
        public readonly List<int> Statuses = new List<int>();
        public readonly List<string> Responses = new List<string>();
        public readonly List<string> Bodies = new List<string>();
        public readonly List<string> Authorizations = new List<string>();
        private int _index;

        public BridgeResponse Send(string method, string url, string authorization, string body, int timeoutMilliseconds)
        {
            Bodies.Add(body);
            Authorizations.Add(authorization);
            var status = _index < Statuses.Count ? Statuses[_index] : 200;
            var response = _index < Responses.Count ? Responses[_index] : "{\"revision\":\"7\"}";
            _index++;
            return new BridgeResponse { Status = status, Body = status == 0 ? null : response };
        }
    }

    private static BridgeCredential TestCredential()
    {
        string reason;
        return BridgeCredential.Parse(
            Credential("http://127.0.0.1:1", "alpha", "00000000000000000000000000000006", "00000000000000000000000000000010", new string('b', 64)),
            out reason);
    }

    private static void RetryRules()
    {
        var transport = new ScriptedTransport();
        transport.Statuses.AddRange(new[] { 0, 503, 200 });
        var client = new BridgeClient(TestCredential(), transport, null, 3, 1, 1000);
        var body = new Dictionary<string, object> { { "requestId", "x" } };
        var result = client.Post("/v1/x", body);
        Check("retry-then-accepted", result.Outcome == BridgeOutcome.Accepted && result.Attempts == 3, result.Outcome + " " + result.Attempts);
        Check("retry-sends-identical-bytes", transport.Bodies.Count == 3 && transport.Bodies[0] == transport.Bodies[2], null);
        Check("retry-sends-bearer", transport.Authorizations[0] == "Bearer " + new string('b', 64), null);

        transport = new ScriptedTransport();
        transport.Statuses.AddRange(new[] { 0, 0, 0 });
        result = new BridgeClient(TestCredential(), transport, null, 3, 1, 1000).Post("/v1/x", body);
        Check("exhausted-is-uncertain", result.Outcome == BridgeOutcome.Uncertain && result.Attempts == 3, result.Outcome.ToString());

        transport = new ScriptedTransport();
        transport.Statuses.Add(409);
        result = new BridgeClient(TestCredential(), transport, null, 3, 1, 1000).Post("/v1/x", body);
        Check("conflict-is-refused-without-retry", result.Outcome == BridgeOutcome.Refused && result.Attempts == 1, result.Outcome.ToString());
    }

    /// <summary>
    /// Defence in depth: even if the Controller served a grant to this
    /// credential, the worker refuses one whose committed destination session
    /// is not the session in its bridge file, and claims nothing.
    /// </summary>
    private static void SessionMismatch(string fixtureDirectory, string scratch)
    {
        var fixture = Json.DeserializeObject(File.ReadAllText(Path.Combine(fixtureDirectory, "activation-grant.fixture.json")));
        var grant = Child(fixture, "grant") as Dictionary<string, object>;
        var channel = Path.Combine(scratch, "session-mismatch");
        var inbox = Path.Combine(channel, "inbox");
        Directory.CreateDirectory(inbox);
        var payload = new byte[] { 7, 7, 7 };
        File.WriteAllBytes(Path.Combine(inbox, "p.pb"), payload);
        File.WriteAllText(Path.Combine(inbox, "e.json"), Json.Serialize(new Dictionary<string, object>
        {
            { "schema", "heimdall.transfer.v1" }, { "payload", "p.pb" }, { "payloadSha256", Sha(payload) },
            { "structureHash", Text(grant, "structuralSha256") }, { "blocks", 1 }
        }));
        var transport = new ScriptedTransport();
        // Since F2 the envelope first reads its row's kind, and only then the
        // grant. With the grant as the only scripted answer, the kind read
        // consumed it and the session check never ran (L1-19 follow-up).
        transport.Responses.Add("{\"kind\":\"grid\",\"revision\":\"5\"}");
        transport.Responses.Add(Json.Serialize(grant));
        string reason;
        // Same node as the grant's destination, different session.
        var credential = BridgeCredential.Parse(
            Credential("http://127.0.0.1:1", Text(grant, "destinationNode"), Text(grant, "destinationWorld"), "000000000000000000000000000000ff", new string('c', 64)),
            out reason);
        var events = new List<string>();
        var worker = new DestinationWorker(
            new DestinationOptions
            {
                Channel = channel,
                AttemptKey = Text(grant, "attemptKey"),
                LogicalGrid = Text(grant, "logicalGridId"),
                Node = Text(grant, "destinationNode"),
                Client = new BridgeClient(credential, transport, null, 1, 1, 1000),
                Report = (name, pairs) => events.Add(name + " " + string.Join(" ", pairs))
            },
            new ActivationClaimStore(channel, Text(grant, "attemptKey")));
        worker.RunOnce();
        ReadyActivation ready;
        Check(
            "foreign-session-grant-refused-without-claim",
            !worker.TryTakeReady(out ready) &&
            events.Exists(e => e.Contains(DestinationWorker.ReasonGrantSession)) &&
            !File.Exists(Path.Combine(channel, "activation-claim.json")),
            string.Join(" | ", events.ToArray()));
    }

    // ------------------------------------------------------------------
    // Against the real Rust Controller.
    // ------------------------------------------------------------------

    private static string Hex(int value)
    {
        return value.ToString("x32", CultureInfo.InvariantCulture);
    }

    private static string Sha(byte[] bytes)
    {
        using (var sha = SHA256.Create())
        {
            return TransferWire.Hex(sha.ComputeHash(bytes));
        }
    }

    private static BridgeClient ClientFor(string controller, string node, string world, string session, string token)
    {
        string reason;
        var credential = BridgeCredential.Parse(Credential(controller, node, world, session, token), out reason);
        if (credential == null)
        {
            throw new InvalidOperationException("credential " + reason);
        }

        return new BridgeClient(credential, new HttpBridgeTransport(), null, 2, 50, 5000);
    }

    private static string Enroll(BridgeClient operatorClient, string node, string world, string session)
    {
        var result = operatorClient.Post("/v1/nodes/enroll", new Dictionary<string, object>
        {
            { "node", node }, { "world", world }, { "session", session }
        });
        Check("enroll-" + node + "-" + session.TrimStart('0'), result.Outcome == BridgeOutcome.Accepted, result.Status + " " + result.Body);
        return result.Field("credential");
    }

    private static BridgeResult Command(BridgeClient client, string grid, string kind, int request, long revision, Dictionary<string, object> body)
    {
        return client.Post("/v1/authority/" + grid + "/commands", TransferWire.Request(Hex(request), revision, kind, body));
    }

    private static void AgainstController(string controller, string operatorToken, string scratch)
    {
        var world6 = Hex(6);
        var world8 = Hex(8);
        var operatorClient = ClientFor(controller, "operator", world6, Hex(1), operatorToken);
        var alphaToken = Enroll(operatorClient, "alpha", world6, Hex(0x10));
        var betaToken = Enroll(operatorClient, "beta", world8, Hex(0x12));
        var alpha = ClientFor(controller, "alpha", world6, Hex(0x10), alphaToken);
        var beta = ClientFor(controller, "beta", world8, Hex(0x12), betaToken);

        var payload = new UTF8Encoding(false).GetBytes("bridge integration payload");
        var payloadSha = Sha(payload);
        var structural = Sha(new UTF8Encoding(false).GetBytes("structure"));
        var grid = Hex(0x41);
        var proposal = new WireProposal
        {
            Cluster = Hex(1), LogicalGrid = grid, Origin = "alpha", Sequence = "1", Attempt = Hex(0x3e8),
            SourceNode = "alpha", SourceWorld = world6, SourceSession = Hex(0x10), SourceLocalEntity = "41",
            DestinationNode = "beta", DestinationWorld = world8, DestinationSession = Hex(0x12), ExpectedEpoch = "3"
        };
        var steps = new[]
        {
            Command(operatorClient, grid, "register", 1, 0, TransferWire.Register("alpha", "3")),
            Command(alpha, grid, "propose", 2, 1, TransferWire.ProposalOnly(proposal)),
            Command(alpha, grid, "fence", 3, 2, TransferWire.ProposalOnly(proposal)),
            Command(beta, grid, "stage", 4, 3, TransferWire.Stage(proposal, payloadSha, structural, TransferWire.Hex(payload))),
            Command(operatorClient, grid, "grant", 5, 4, TransferWire.ProposalOnly(proposal))
        };
        for (var index = 0; index < steps.Length; index++)
        {
            Check(
                "controller-step-" + (index + 1),
                steps[index].Outcome == BridgeOutcome.Accepted && steps[index].Field("revision") == (index + 1).ToString(CultureInfo.InvariantCulture),
                steps[index].Status + " " + steps[index].Body);
        }

        // Destination channel with one envelope.
        var channel = Path.Combine(scratch, "beta-channel");
        var inbox = Path.Combine(channel, "inbox");
        Directory.CreateDirectory(inbox);
        File.WriteAllBytes(Path.Combine(inbox, "payload-41.pb"), payload);
        File.WriteAllText(Path.Combine(inbox, "response-1.json"), Json.Serialize(new Dictionary<string, object>
        {
            { "schema", "heimdall.transfer.v1" }, { "requestId", "r1" }, { "payload", "payload-41.pb" },
            { "payloadSha256", payloadSha }, { "structureHash", structural }, { "blocks", 2 }
        }));
        var events = new List<string>();
        Func<BridgeClient, DestinationWorker> worker = client => new DestinationWorker(
            new DestinationOptions
            {
                Channel = channel,
                AttemptKey = proposal.AttemptKey,
                LogicalGrid = grid,
                Node = "beta",
                Client = client,
                EngineSaving = () => false,
                Report = (name, pairs) => events.Add(name + " " + string.Join(" ", pairs))
            },
            new ActivationClaimStore(channel, proposal.AttemptKey));

        var first = worker(beta);
        first.RunOnce();
        ReadyActivation ready;
        var took = first.TryTakeReady(out ready);
        Check("worker-activates-and-hands-over", took && ready != null && Sha(ready.Payload) == payloadSha && ready.GrantRevision == "6",
              string.Join(" | ", events.ToArray()));
        Check("worker-claimed-before-handover", File.Exists(Path.Combine(channel, "activation-claim.json")), null);
        Check("worker-reported-new-activation", events.Exists(e => e.StartsWith("dest-activated", StringComparison.Ordinal) && e.Contains("newActivation True")),
              string.Join(" | ", events.ToArray()));

        // A second envelope for the same channel can never dispatch again.
        File.WriteAllText(Path.Combine(inbox, "response-2.json"), File.ReadAllText(Path.Combine(inbox, "response-1.json")));
        first.RunOnce();
        ReadyActivation again;
        Check("worker-second-envelope-refused", !first.TryTakeReady(out again) &&
              events.Exists(e => e.Contains("response-2.json") && e.Contains(ActivationClaimStore.ReasonAlreadyDispatched)),
              string.Join(" | ", events.ToArray()));

        // The game thread spawned it as entity 900, and a save that began after
        // the spawn completed: durable receipt, then acknowledge.
        if (ready != null)
        {
            first.ReportSaved(ready, 900, Sector(Path.Combine(scratch, "beta-world"), 900), DateTime.UtcNow.AddSeconds(-1));
        }

        first.RunOnce();
        var receipt = Path.Combine(channel, DestinationWorker.ReceiptFile);
        var marker = Path.Combine(channel, DestinationWorker.AcknowledgedFile);
        Check("receipt-written-before-acknowledge", File.Exists(receipt), null);
        var markerData = File.Exists(marker) ? Json.DeserializeObject(File.ReadAllText(marker)) : null;
        Check("acknowledged-at-revision-7", Text(markerData, "outcome") == "Accepted" && Text(markerData, "revision") == "7" &&
              Text(markerData, "replayedRequest") == "False", File.Exists(marker) ? File.ReadAllText(marker) : "no marker");

        // The acceptance case: the reply was lost after the destination saved.
        // Model it as the marker never having been written, then restart.
        File.Delete(marker);
        var restarted = worker(beta);
        Check("restart-reloads-pending-acknowledge", restarted.AcknowledgePending, null);
        restarted.RunOnce();
        markerData = File.Exists(marker) ? Json.DeserializeObject(File.ReadAllText(marker)) : null;
        Check("lost-reply-retry-replays-same-request", Text(markerData, "outcome") == "Accepted" && Text(markerData, "revision") == "7" &&
              Text(markerData, "replayedRequest") == "True", File.Exists(marker) ? File.ReadAllText(marker) : "no marker");
        ReadyActivation none;
        Check("restart-never-hands-over-again", !restarted.TryTakeReady(out none), null);

        // A rebooted destination session: the old credential is refused, and the
        // new one does not match the committed destination session.
        var newBeta = Enroll(operatorClient, "beta", world8, Hex(0x13));
        var oldRead = beta.Get("/v1/authority/" + grid + "/activation");
        Check("stale-credential-refused", oldRead.Outcome == BridgeOutcome.Refused && oldRead.Status == 401, oldRead.Status.ToString());
        var staleChannel = Path.Combine(scratch, "beta-rebooted");
        Directory.CreateDirectory(Path.Combine(staleChannel, "inbox"));
        File.WriteAllBytes(Path.Combine(staleChannel, "inbox", "payload-41.pb"), payload);
        File.WriteAllText(Path.Combine(staleChannel, "inbox", "response-1.json"), File.ReadAllText(Path.Combine(inbox, "response-1.json")));
        var staleEvents = new List<string>();
        var staleWorker = new DestinationWorker(
            new DestinationOptions
            {
                Channel = staleChannel,
                AttemptKey = proposal.AttemptKey,
                LogicalGrid = grid,
                Node = "beta",
                Client = ClientFor(controller, "beta", world8, Hex(0x13), newBeta),
                Report = (name, pairs) => staleEvents.Add(name + " " + string.Join(" ", pairs))
            },
            new ActivationClaimStore(staleChannel, proposal.AttemptKey));
        staleWorker.RunOnce();
        Check("new-session-cannot-take-old-grant", !staleWorker.TryTakeReady(out none) &&
              staleEvents.Exists(e => e.Contains(DestinationWorker.ReasonGrantForbidden) && e.Contains("status 403")) &&
              !File.Exists(Path.Combine(staleChannel, "activation-claim.json")),
              string.Join(" | ", staleEvents.ToArray()));
    }

    /// <summary>A minimal saved sector holding one grid entity id; returns the world directory.</summary>
    private static string Sector(string world, long entity)
    {
        Directory.CreateDirectory(world);
        File.WriteAllText(
            Path.Combine(world, SaveEvidence.SectorFile),
            "<?xml version=\"1.0\"?>\n<MyObjectBuilder_Sector>\n  <SectorObjects>\n    <MyObjectBuilder_EntityBase>\n      <EntityId>" +
            entity.ToString(CultureInfo.InvariantCulture) + "</EntityId>\n    </MyObjectBuilder_EntityBase>\n  </SectorObjects>\n</MyObjectBuilder_Sector>\n",
            new UTF8Encoding(false));
        return world;
    }

    private static string Phase(BridgeClient client, string grid)
    {
        var read = client.Get("/v1/authority/" + grid);
        return read.Field("phase") + "@" + read.Field("revision") + ":" + read.Field("owner_node");
    }

    private static int Count(List<string> events, string prefix)
    {
        return events.FindAll(e => e.StartsWith(prefix, StringComparison.Ordinal)).Count;
    }

    /// <summary>
    /// Slice C offline: the real Controller, the shipped source worker and the
    /// shipped destination worker, no engine. The test plays the tick (snapshot,
    /// spawn, removal, saves), the host (enrollment) and the operator (register,
    /// grant). It drives the acceptance case: the destination's acknowledge
    /// commits, its reply is lost, the destination restarts with a new session,
    /// re-sends the same request and gets a replay; there is never a second
    /// hand-over, and the source stays fenced until DestinationSaved.
    /// </summary>
    private static void JoinedTransfer(string controller, string operatorToken, string scratch)
    {
        var world6 = Hex(6);
        var world8 = Hex(8);
        var grid = Hex(0x51);
        var operatorClient = ClientFor(controller, "operator", world6, Hex(1), operatorToken);
        var alpha = ClientFor(controller, "alpha", world6, Hex(0x20), Enroll(operatorClient, "alpha", world6, Hex(0x20)));
        var beta = ClientFor(controller, "beta", world8, Hex(0x22), Enroll(operatorClient, "beta", world8, Hex(0x22)));
        var register = Command(operatorClient, grid, "register", 101, 0, TransferWire.Register("alpha", "3"));
        Check("joined-register", register.Outcome == BridgeOutcome.Accepted, register.Status + " " + register.Body);

        var alphaChannel = Path.Combine(scratch, "joined-alpha");
        var betaChannel = Path.Combine(scratch, "joined-beta");
        Directory.CreateDirectory(Path.Combine(alphaChannel, "requests"));
        Directory.CreateDirectory(Path.Combine(betaChannel, "inbox"));
        File.WriteAllText(Path.Combine(alphaChannel, "requests", "transfer-1.json"), Json.Serialize(new Dictionary<string, object>
        {
            { "schema", SourceWorker.RequestSchema }, { "logicalGrid", grid }, { "grid", "4242" },
            { "origin", "alpha" }, { "sequence", "1" }, { "attempt", Hex(0x7d0) }, { "expectedEpoch", "3" },
            { "destination", new Dictionary<string, object> { { "node", "beta" }, { "world", world8 }, { "session", Hex(0x22) } } }
        }));

        var sourceEvents = new List<string>();
        var fenced = new List<long>();
        var source = new SourceWorker(new SourceOptions
        {
            Channel = alphaChannel,
            Client = alpha,
            Engage = id => { if (!fenced.Contains(id)) { fenced.Add(id); sourceEvents.Add("tick-engaged " + id); } },
            EngineSaving = () => false,
            Report = (name, pairs) => sourceEvents.Add(name + " " + string.Join(" ", pairs))
        });
        SourceExportRequest export = null;
        for (var round = 0; round < 8 && export == null; round++)
        {
            source.RunOnce();
            // The tick resolves the root's physical group: root 4242 and a subgrid 4243.
            SourceExportRequest resolve;
            if (source.TryTakeResolve(out resolve))
            {
                resolve.Members = new long[] { 4242, 4243 };
                source.CompleteResolve(resolve);
            }

            source.TryTakeExport(out export);
        }

        var engagedAt = sourceEvents.FindIndex(e => e.StartsWith("tick-engaged 4242", StringComparison.Ordinal));
        var fencedAt = sourceEvents.FindIndex(e => e.StartsWith("source-fence key", StringComparison.Ordinal));
        Check("source-proposes-then-fences", Count(sourceEvents, "source-propose ") == 1 && fencedAt >= 0,
              string.Join(" | ", sourceEvents.ToArray()));
        Check("gate-engaged-before-controller-is-told", engagedAt >= 0 && engagedAt < fencedAt, engagedAt + " < " + fencedAt);
        var durable = SourceWorker.DurableFences(alphaChannel, null);
        Check("fence-record-is-durable-for-every-member", durable.Contains(4242) && durable.Contains(4243), string.Join(",", durable.ConvertAll(x => x.ToString()).ToArray()));
        Check("every-member-fenced", fenced.Contains(4242) && fenced.Contains(4243), null);
        Check("export-requested-after-fence", export != null && export.LocalEntity == 4242 && export.Members != null && export.Members.Length == 2, Phase(operatorClient, grid));

        var payload = new UTF8Encoding(false).GetBytes("joined transfer payload");
        var structure = Sha(new UTF8Encoding(false).GetBytes("joined structure"));
        source.CompleteExport(new SourceExport
        {
            Key = export == null ? string.Empty : export.Key, Payload = payload, StructureSha256 = structure,
            StructureScheme = "heimdall.grid.structure/1", Blocks = 3, Detail = "offline"
        });
        source.RunOnce();
        source.RunOnce();
        // Slice D: no relay. The source offered the exact bytes to the Controller.
        Check("source-offers-bytes-to-controller", Count(sourceEvents, "source-offered ") == 1 &&
              !Directory.Exists(Path.Combine(alphaChannel, "outbox")) && Phase(operatorClient, grid) == "SourceFenced@4:alpha",
              Phase(operatorClient, grid) + " " + string.Join(" | ", sourceEvents.ToArray()));
        var offerRead = alpha.Get("/v1/authority/" + grid + "/offer");
        Check("source-cannot-read-the-offer", offerRead.Status == 403, offerRead.Status.ToString());
        var attemptKey = "heimdall-attempt.v1:" + Hex(1) + ":alpha:1:" + Hex(0x7d0);

        var betaEvents = new List<string>();
        var engineSaving = false;
        Func<BridgeClient, string, DestinationWorker> destination = (client, fault) => new DestinationWorker(
            new DestinationOptions
            {
                Channel = betaChannel,
                AttemptKey = attemptKey,
                LogicalGrid = grid,
                Node = "beta",
                Client = client,
                Fault = fault,
                EngineSaving = () => engineSaving,
                Report = (name, pairs) => betaEvents.Add(name + " " + string.Join(" ", pairs))
            },
            new ActivationClaimStore(betaChannel, attemptKey));
        var first = destination(beta, DestinationWorker.FaultAckReplyLost);
        first.RunOnce();
        Check("destination-stages-exact-bytes", Count(betaEvents, "dest-staged ") == 1 && Phase(operatorClient, grid).StartsWith("DestinationStaged@5", StringComparison.Ordinal) &&
              Count(betaEvents, "dest-offer-received ") == 1,
              Phase(operatorClient, grid) + " " + string.Join(" | ", betaEvents.ToArray()));

        // While staged and before any grant, the source is fenced and nothing is writable.
        Check("source-fenced-before-grant", fenced.Contains(4242), null);
        var offerProposal = operatorClient.Get("/v1/authority/" + grid + "/offer").Json;
        var grant = Command(operatorClient, grid, "grant", 102, 5, TransferWire.ProposalOnly(
            TransferWire.ProposalFromWire(Child(offerProposal, "proposal") as Dictionary<string, object>)));
        Check("joined-operator-grant", grant.Outcome == BridgeOutcome.Accepted && grant.Field("revision") == "6", grant.Status + " " + grant.Body);

        first.RunOnce();
        ReadyActivation ready;
        var handed = first.TryTakeReady(out ready);
        Check("destination-activates-and-hands-over-once", handed && ready != null && Sha(ready.Payload) == Sha(payload) &&
              ready.StructureScheme == "heimdall.grid.structure/1", string.Join(" | ", betaEvents.ToArray()));
        if (!handed)
        {
            return;
        }

        // The tick spawned it as 9001; a save that began after the spawn took its
        // snapshot. While the engine is still writing, or the world file on disk
        // lacks the copy, there is no receipt (live slice C finding).
        var betaWorld = Path.Combine(scratch, "joined-beta-world");
        var began = DateTime.UtcNow.AddSeconds(-1);
        engineSaving = true;
        first.ReportSaved(ready, 9001, Sector(betaWorld, 1), began);
        first.RunOnce();
        Check("no-receipt-while-engine-saving", !File.Exists(Path.Combine(betaChannel, DestinationWorker.ReceiptFile)) &&
              betaEvents.Exists(e => e.StartsWith("dest-save-waiting", StringComparison.Ordinal) && e.Contains("engine-saving")),
              string.Join(" | ", betaEvents.ToArray()));
        engineSaving = false;
        first.RunOnce();
        Check("no-receipt-when-saved-world-lacks-copy", !File.Exists(Path.Combine(betaChannel, DestinationWorker.ReceiptFile)) &&
              betaEvents.Exists(e => e.StartsWith("dest-save-contradicted", StringComparison.Ordinal)),
              string.Join(" | ", betaEvents.ToArray()));
        first.RunOnce();
        var saveHold = OpenHold(operatorClient, grid, "dest-save-contradicted");
        Check("contradicted-save-raises-destination-hold", saveHold != null && Text(saveHold, "side") == "destination", string.Join(" | ", betaEvents.ToArray()));
        if (saveHold != null)
        {
            var released = Resolve(operatorClient, saveHold, "release");
            Check("operator-releases-save-hold", released.Outcome == BridgeOutcome.Accepted, released.Status + " " + released.Body);
            first.RunOnce();
            Check("release-re-arms-the-save", first.TakeRearmSave() && !first.TakeRearmSave(), string.Join(" | ", betaEvents.ToArray()));
        }

        Sector(betaWorld, 9001);
        first.ReportSaved(ready, 9001, betaWorld, began);
        first.RunOnce();
        Check("acknowledge-committed-reply-lost", Count(betaEvents, "dest-fault-ack-reply-lost ") == 1 &&
              !File.Exists(Path.Combine(betaChannel, DestinationWorker.AcknowledgedFile)) &&
              Phase(operatorClient, grid) == "DestinationSaved@8:beta", Phase(operatorClient, grid));
        first.Dispose();

        // Restart: the host enrolls a new session; the old credential is gone.
        var restartedClient = ClientFor(controller, "beta", world8, Hex(0x23), Enroll(operatorClient, "beta", world8, Hex(0x23)));
        var restarted = destination(restartedClient, string.Empty);
        Check("restart-has-pending-acknowledge", restarted.AcknowledgePending, null);
        restarted.RunOnce();
        var marker = Path.Combine(betaChannel, DestinationWorker.AcknowledgedFile);
        var markerData = File.Exists(marker) ? Json.DeserializeObject(File.ReadAllText(marker)) : null;
        Check("successor-resend-replays-the-committed-acknowledge", Text(markerData, "outcome") == "Accepted" &&
              Text(markerData, "revision") == "8" && Text(markerData, "replayedRequest") == "True",
              File.Exists(marker) ? File.ReadAllText(marker) : string.Join(" | ", betaEvents.ToArray()));
        ReadyActivation none;
        Check("restart-never-hands-over-again", !restarted.TryTakeReady(out none) &&
              betaEvents.Exists(e => e.Contains(DestinationWorker.ReasonAlreadySaved)), string.Join(" | ", betaEvents.ToArray()));

        // Source cleanup: removal only after DestinationSaved, then a save, then retire.
        SourceExportRequest removal = null;
        for (var round = 0; round < 3 && removal == null; round++)
        {
            source.RunOnce();
            source.TryTakeRemoval(out removal);
        }

        Check("removal-requested-only-after-destination-saved", removal != null && removal.LocalEntity == 4242 &&
              removal.Members != null && removal.Members.Length == 2, string.Join(" | ", sourceEvents.ToArray()));
        if (removal == null)
        {
            return;
        }

        source.ReportRemoved(removal.Key);
        source.RunOnce();
        // The saved world still holds the source grid: no cleanup receipt.
        var alphaWorld = Path.Combine(scratch, "joined-alpha-world");
        source.ReportSaved(removal.Key, Sector(alphaWorld, 4242), DateTime.UtcNow.AddSeconds(-1));
        source.RunOnce();
        Check("no-cleanup-receipt-while-saved-world-holds-grid", !File.Exists(Path.Combine(alphaChannel, "source", removal.Key, SourceWorker.ReceiptFile)) &&
              sourceEvents.Exists(e => e.StartsWith("source-save-contradicted", StringComparison.Ordinal)),
              string.Join(" | ", sourceEvents.ToArray()));
        source.ReportSaved(removal.Key, Sector(alphaWorld, 4243), DateTime.UtcNow.AddSeconds(-1));
        source.RunOnce();
        Check("no-cleanup-receipt-while-a-member-remains", !File.Exists(Path.Combine(alphaChannel, "source", removal.Key, SourceWorker.ReceiptFile)), null);
        source.ReportSaved(removal.Key, Sector(alphaWorld, 1), DateTime.UtcNow.AddSeconds(-1));
        source.RunOnce();
        var retired = Path.Combine(alphaChannel, "source", removal.Key, SourceWorker.RetiredFile);
        var retiredData = File.Exists(retired) ? Json.DeserializeObject(File.ReadAllText(retired)) : null;
        Check("source-retires-with-committed-checkpoint", Text(retiredData, "outcome") == "Accepted" && Text(retiredData, "revision") == "9",
              File.Exists(retired) ? File.ReadAllText(retired) : string.Join(" | ", sourceEvents.ToArray()));
        Check("exactly-one-writable-owner", Phase(operatorClient, grid) == "SourceRetired@9:beta" && Count(betaEvents, "dest-authorized ") == 1,
              Phase(operatorClient, grid));
    }

    private static Dictionary<string, object> OpenHold(BridgeClient operatorClient, string grid, string reason)
    {
        var list = operatorClient.Get("/v1/holds?status=open");
        var holds = list.Json == null ? null : list.Json["holds"] as System.Collections.ArrayList;
        if (holds == null)
        {
            return null;
        }

        foreach (var item in holds)
        {
            var hold = item as Dictionary<string, object>;
            if (hold != null && Text(hold, "logicalGrid") == grid && Text(hold, "reason") == reason)
            {
                return hold;
            }
        }

        return null;
    }

    private static BridgeResult Resolve(BridgeClient operatorClient, Dictionary<string, object> hold, string action)
    {
        return operatorClient.Post("/v1/holds/" + Text(hold, "id") + "/resolve", new Dictionary<string, object>
        {
            { "action", action }, { "expectedRevision", Text(hold, "revision") }, { "note", "offline test" }
        });
    }

    /// <summary>
    /// Slice E item 7, plugin half: the source holds an attempt whose group
    /// changed after the fence; the operator abandons it before the grant;
    /// the source sees SourceOwns and releases every fenced member.
    /// </summary>
    private static void HoldReview(string controller, string operatorToken, string scratch)
    {
        var world6 = Hex(6);
        var world8 = Hex(8);
        var grid = Hex(0x61);
        var operatorClient = ClientFor(controller, "operator", world6, Hex(1), operatorToken);
        var alpha = ClientFor(controller, "alpha", world6, Hex(0x30), Enroll(operatorClient, "alpha", world6, Hex(0x30)));
        Enroll(operatorClient, "beta", world8, Hex(0x32));
        Command(operatorClient, grid, "register", 201, 0, TransferWire.Register("alpha", "1"));
        var channel = Path.Combine(scratch, "hold-alpha");
        Directory.CreateDirectory(Path.Combine(channel, "requests"));
        File.WriteAllText(Path.Combine(channel, "requests", "transfer-1.json"), Json.Serialize(new Dictionary<string, object>
        {
            { "schema", SourceWorker.RequestSchema }, { "logicalGrid", grid }, { "grid", "5151" },
            { "origin", "alpha" }, { "sequence", "1" }, { "attempt", Hex(0x900) }, { "expectedEpoch", "1" },
            { "destination", new Dictionary<string, object> { { "node", "beta" }, { "world", world8 }, { "session", Hex(0x32) } } }
        }));
        var events = new List<string>();
        var fenced = new List<long>();
        var source = new SourceWorker(new SourceOptions
        {
            Channel = channel,
            Client = alpha,
            Engage = id => { if (!fenced.Contains(id)) fenced.Add(id); },
            Release = id => fenced.Remove(id),
            EngineSaving = () => false,
            Report = (name, pairs) => events.Add(name + " " + string.Join(" ", pairs))
        });
        SourceExportRequest export = null;
        for (var round = 0; round < 8 && export == null; round++)
        {
            source.RunOnce();
            SourceExportRequest resolve;
            if (source.TryTakeResolve(out resolve))
            {
                resolve.Members = new long[] { 5151, 5152 };
                source.CompleteResolve(resolve);
            }

            source.TryTakeExport(out export);
        }

        if (export == null)
        {
            Check("hold-source-export-requested", false, string.Join(" | ", events.ToArray()));
            return;
        }

        // The tick found the group changed since the fence.
        source.CompleteExport(new SourceExport { Key = export.Key, Detail = "group-changed:5151,5152,5153" });
        source.RunOnce();
        source.RunOnce();
        var hold = OpenHold(operatorClient, grid, "group-changed");
        Check("source-raises-group-changed-hold", hold != null && Text(hold, "side") == "source" && Text(hold, "phase") == "SourceFenced",
              string.Join(" | ", events.ToArray()));
        Check("held-source-stays-fenced", fenced.Contains(5151) && fenced.Contains(5152), null);
        if (hold == null)
        {
            return;
        }

        var resolved = Resolve(operatorClient, hold, "abandon");
        Check("operator-abandons-before-grant", resolved.Outcome == BridgeOutcome.Accepted && resolved.Field("revision") == "4", resolved.Status + " " + resolved.Body);
        source.RunOnce();
        source.RunOnce();
        Check("abandoned-source-releases-every-member", fenced.Count == 0 && events.Exists(e => e.StartsWith("source-abandoned ", StringComparison.Ordinal)) &&
              File.Exists(Path.Combine(channel, "source", export.Key, "fence.abandoned.json")) &&
              SourceWorker.DurableFences(channel, null).Count == 0,
              string.Join(" | ", events.ToArray()));
        var detail = operatorClient.Get("/v1/holds/" + Text(hold, "id"));
        var audit = detail.Json == null ? null : detail.Json["audit"] as System.Collections.ArrayList;
        Check("hold-audit-has-report-and-resolution", audit != null && audit.Count == 2, detail.Body);
    }

    /// <summary>Slice E item 6: the owner-map container round-trips and refuses a bad header.</summary>
    private static void PayloadContainer()
    {
        var blueprint = new byte[] { 1, 2, 3, 4, 5 };
        var owners = new Dictionary<long, string> { { 0, "nobody" }, { 144115188075855873, "steam:76561198000000001" }, { 42, "id:42" } };
        var wrapped = TransferPayload.Wrap(blueprint, owners);
        byte[] back;
        Dictionary<long, string> map;
        Check("payload-container-round-trips", TransferPayload.TryUnwrap(wrapped, out back, out map) && Sha(back) == Sha(blueprint) &&
              map.Count == 3 && map[144115188075855873] == "steam:76561198000000001", null);
        Check("bare-blueprint-has-no-owner-map", TransferPayload.TryUnwrap(blueprint, out back, out map) && back == blueprint && map.Count == 0, null);
        var broken = (byte[])wrapped.Clone();
        broken[TransferPayload.Magic.Length] = 0x7f;
        Check("oversized-header-is-refused", !TransferPayload.TryUnwrap(broken, out back, out map) && back == null, null);
        Check("steam-key-parses", TransferPayload.SteamOf("steam:76561198000000001") == 76561198000000001UL && TransferPayload.SteamOf("id:5") == 0, null);
    }

    /// <summary>
    /// L1-19: a destination restarted after the grant and before its save,
    /// and a source whose subject is gone.
    /// </summary>
    /// <summary>Answers by request, so a test does not depend on the worker's call order.</summary>
    private sealed class RoutedTransport : IBridgeTransport
    {
        public readonly List<string> Calls = new List<string>();
        public Func<string, string, string, BridgeResponse> Route;

        public BridgeResponse Send(string method, string url, string authorization, string body, int timeoutMilliseconds)
        {
            var path = url.Substring(url.IndexOf("/v1/", StringComparison.Ordinal));
            Calls.Add(method + " " + path);
            return Route(method, path, body);
        }
    }

    /// <summary>
    /// L1-21a (L1-14 run 3): a refused save acknowledgement is never logged as
    /// acknowledged. A transient failure is resent; a final refusal raises an
    /// ack-refused hold, the ack waits for the owner, survives a restart, and
    /// the owner's retry resends the same request. An abandon settles it as
    /// not acknowledged.
    /// </summary>
    private static void RefusedAcknowledge(string scratch)
    {
        var grid = Hex(0x51);
        var proposal = new WireProposal
        {
            Cluster = Hex(1), LogicalGrid = grid, Origin = "beta", Sequence = "1", Attempt = Hex(0x7d0),
            SourceNode = "beta", SourceWorld = Hex(8), SourceSession = Hex(0x12), SourceLocalEntity = "400",
            DestinationNode = "alpha", DestinationWorld = Hex(6), DestinationSession = Hex(0x10), ExpectedEpoch = "4"
        };
        var digest = new string('a', 64);
        var acknowledge = TransferWire.Request(
            "ack-" + new string('c', 28), 6, "acknowledge",
            TransferWire.Acknowledge(proposal, TransferWire.Replica("alpha", Hex(6), Hex(0x10), "500"), "1", digest, digest));
        Func<string, DestinationWorker> start = null;
        var events = new List<string>();
        var transport = new RoutedTransport();
        var ackAnswers = new Queue<int>(new[] { 503, 409 });
        var holdStatus = "open";
        var holdAction = string.Empty;
        transport.Route = (method, path, body) =>
        {
            if (method == "POST" && path.EndsWith("/commands", StringComparison.Ordinal))
            {
                var status = ackAnswers.Count > 0 ? ackAnswers.Dequeue() : 200;
                return new BridgeResponse
                {
                    Status = status,
                    Body = status == 200 ? "{\"revision\":\"7\",\"replayedRequest\":false}"
                        : status == 409 ? "{\"error\":\"cleanup-expectation-conflict\"}" : "{\"error\":\"busy\"}"
                };
            }

            if (method == "POST" && path.EndsWith("/holds", StringComparison.Ordinal))
            {
                return new BridgeResponse { Status = 201, Body = "{\"hold\":{\"id\":5},\"existing\":false}" };
            }

            if (method == "GET" && path.EndsWith("/holds", StringComparison.Ordinal))
            {
                return new BridgeResponse
                {
                    Status = 200,
                    Body = "{\"holds\":[{\"id\":5,\"status\":\"" + holdStatus + "\",\"action\":\"" + holdAction + "\"}]}"
                };
            }

            return new BridgeResponse { Status = 404, Body = "{\"error\":\"unexpected\"}" };
        };
        var client = new BridgeClient(TestCredential(), transport, null, 1, 1, 1000);
        start = channel => new DestinationWorker(
            new DestinationOptions
            {
                Channel = channel,
                AttemptKey = proposal.AttemptKey,
                LogicalGrid = grid,
                Node = "alpha",
                Client = client,
                EngineSaving = () => false,
                Report = (name, pairs) => events.Add(name + " " + string.Join(" ", pairs))
            },
            new ActivationClaimStore(channel, proposal.AttemptKey));
        Func<string, DestinationWorker> saved = name =>
        {
            var channel = Path.Combine(scratch, name);
            Directory.CreateDirectory(channel);
            File.WriteAllText(
                Path.Combine(channel, DestinationWorker.ReceiptFile),
                Json.Serialize(new Dictionary<string, object> { { "acknowledge", acknowledge } }));
            return start(channel);
        };
        Func<int> ackSends = () => transport.Calls.FindAll(c => c.StartsWith("POST", StringComparison.Ordinal) && c.EndsWith("/commands", StringComparison.Ordinal)).Count;
        var log = new Func<string>(() => string.Join(" | ", events.ToArray()));

        var worker = saved("l1-21a-refused");
        var channelPath = Path.Combine(scratch, "l1-21a-refused");
        var marker = Path.Combine(channelPath, DestinationWorker.AcknowledgedFile);
        var refusedMarker = Path.Combine(channelPath, DestinationWorker.AckRefusedFile);

        // 1. Transient (503, after the client's own retries): resent next loop.
        worker.RunOnce();
        Check("l1-21a-transient-is-retried", worker.AcknowledgePending && !worker.Acknowledged && !File.Exists(marker) &&
              events.Exists(e => e.StartsWith("dest-ack-uncertain", StringComparison.Ordinal) && e.Contains("retry true")), log());

        // 2. Final (409): never acknowledged, a hold the owner sees, no resend.
        worker.RunOnce();
        Check("l1-21a-refusal-is-not-acknowledged", !worker.Acknowledged && worker.AcknowledgePending && worker.AcknowledgeRefused &&
              !File.Exists(marker) && File.Exists(refusedMarker), log());
        Check("l1-21a-refusal-logged-final", events.Exists(e => e.StartsWith("dest-ack-refused", StringComparison.Ordinal) &&
              e.Contains("cleanup-expectation-conflict") && e.Contains("final true") && e.Contains("acknowledged false")), log());
        var holdPost = transport.Calls.FindIndex(c => c == "POST /v1/authority/" + grid + "/holds");
        Check("l1-21a-refusal-raises-a-hold", holdPost >= 0 && events.Exists(e => e.StartsWith("dest-hold-reported", StringComparison.Ordinal) && e.Contains("ack-refused")),
              string.Join(" | ", transport.Calls.ToArray()));
        Check("l1-21a-refusal-is-unsettled", !worker.Settled, null);
        var sends = ackSends();
        worker.RunOnce();
        worker.RunOnce();
        Check("l1-21a-no-resend-while-held", ackSends() == sends && worker.AcknowledgeRefused, sends + " vs " + ackSends());

        // 3. A restart keeps the refusal: same hold again, still no resend.
        worker = start(channelPath);
        Check("l1-21a-restart-reloads-the-refusal", worker.AcknowledgeRefused && worker.AcknowledgePending && !worker.Acknowledged, null);
        worker.RunOnce();
        Check("l1-21a-restart-re-raises-not-resends", ackSends() == sends &&
              transport.Calls.FindAll(c => c == "POST /v1/authority/" + grid + "/holds").Count == 2, string.Join(" | ", transport.Calls.ToArray()));

        // 4. The owner retries: the same request is resent and accepted.
        holdStatus = "resolved";
        holdAction = "retry";
        worker.RunOnce();
        Check("l1-21a-owner-retry-resends", events.Exists(e => e.StartsWith("dest-hold-resend-ack", StringComparison.Ordinal)) && !File.Exists(refusedMarker), log());
        worker.RunOnce();
        var data = File.Exists(marker) ? Json.DeserializeObject(File.ReadAllText(marker)) : null;
        Check("l1-21a-retry-acknowledged", worker.Acknowledged && Text(data, "outcome") == "Accepted" && Text(data, "revision") == "7" && ackSends() == sends + 1,
              File.Exists(marker) ? File.ReadAllText(marker) : log());
        Check("l1-21a-settled-after-ack", worker.Settled, null);

        // 5. An abandon settles it as not acknowledged.
        ackAnswers.Enqueue(409);
        holdStatus = "open";
        holdAction = string.Empty;
        var abandoned = saved("l1-21a-abandoned");
        var abandonedMarker = Path.Combine(scratch, "l1-21a-abandoned", DestinationWorker.AcknowledgedFile);
        abandoned.RunOnce();
        Check("l1-21a-second-refusal-held", abandoned.AcknowledgeRefused, log());
        holdStatus = "resolved";
        holdAction = "abandon";
        abandoned.RunOnce();
        data = File.Exists(abandonedMarker) ? Json.DeserializeObject(File.ReadAllText(abandonedMarker)) : null;
        Check("l1-21a-abandon-settles-unacknowledged", !abandoned.Acknowledged && !abandoned.AcknowledgePending && abandoned.Settled &&
              Text(data, "outcome") == "Refused" && Text(data, "closedBy") == "operator-abandon", File.Exists(abandonedMarker) ? File.ReadAllText(abandonedMarker) : log());
        Check("l1-21a-reason-is-reviewable", DestinationWorker.ReasonAckRefused == "ack-refused", null);
    }

    private static void RestartedDestinationAndMissingSubject(string scratch)
    {
        // The grant names the successor session the Controller re-granted.
        var grant = ActivationGrant.FromDictionary(new Dictionary<string, object>
        {
            { "destinationSession", "00000000000000000000000000000012" },
            { "successorSession", "00000000000000000000000000000013" }
        });
        Check("l1-19-grant-carries-the-successor", grant.SuccessorSession == "00000000000000000000000000000013", grant.SuccessorSession);
        Check("l1-19-plain-grant-has-no-successor", ActivationGrant.FromDictionary(new Dictionary<string, object>()).SuccessorSession == string.Empty, null);

        // The claim decision: only a world written wholly before the claim lets
        // the restarted boot claim again; anything unknown holds.
        var claimed = new DateTime(2026, 12, 1, 6, 6, 20, DateTimeKind.Utc);
        Check("l1-19-world-before-claim-respawns", DestinationWorker.ClaimMissedTheWorld(claimed, claimed.AddMinutes(-3)), null);
        Check("l1-19-world-after-claim-holds", !DestinationWorker.ClaimMissedTheWorld(claimed, claimed.AddSeconds(1)), null);
        Check("l1-19-world-at-claim-holds", !DestinationWorker.ClaimMissedTheWorld(claimed, claimed), null);
        Check("l1-19-unknown-world-holds", !DestinationWorker.ClaimMissedTheWorld(claimed, null), null);
        Check("l1-19-unknown-claim-holds", !DestinationWorker.ClaimMissedTheWorld(null, claimed), null);

        // The world's newest write: only the files a load reads count.
        var world = Path.Combine(scratch, "l1-19-world");
        Directory.CreateDirectory(world);
        var sandbox = Path.Combine(world, "SANDBOX_0_0_0_.sbs");
        var checkpoint = Path.Combine(world, "Sandbox.sbc");
        var other = Path.Combine(world, "thumb.jpg");
        File.WriteAllText(sandbox, "x");
        File.WriteAllText(checkpoint, "x");
        File.WriteAllText(other, "x");
        File.SetLastWriteTimeUtc(sandbox, claimed.AddMinutes(-5));
        File.SetLastWriteTimeUtc(checkpoint, claimed.AddMinutes(-4));
        File.SetLastWriteTimeUtc(other, claimed.AddMinutes(5));
        var written = DestinationWorker.WorldWrittenUtc(world);
        Check("l1-19-world-time-is-the-newest-sandbox-file", written.HasValue && written.Value == claimed.AddMinutes(-4), written.HasValue ? written.Value.ToString("o") : "null");
        Check("l1-19-missing-world-is-unknown", !DestinationWorker.WorldWrittenUtc(Path.Combine(world, "absent")).HasValue && !DestinationWorker.WorldWrittenUtc(null).HasValue, null);

        // The claim's own time round-trips.
        var claims = new ActivationClaimStore(Path.Combine(scratch, "l1-19-claim"), "attempt");
        Check("l1-19-no-claim-no-time", !claims.ClaimedUtc().HasValue, null);
        var before = DateTime.UtcNow.AddSeconds(-1);
        Check("l1-19-claim-written", claims.TryClaim("digest"), claims.LastReason);
        var at = claims.ClaimedUtc();
        Check("l1-19-claim-time-reads-back", at.HasValue && at.Value >= before && at.Value <= DateTime.UtcNow.AddSeconds(1), at.HasValue ? at.Value.ToString("o") : "null");
        Check("l1-19-second-claim-refused", !claims.TryClaim("digest") && claims.LastReason == ActivationClaimStore.ReasonAlreadyDispatched, claims.LastReason);
        Check("l1-19-own-boot-claim-stays-refused", DestinationWorker.ClaimedThisBoot(claimed, claimed.AddMinutes(-1)) && DestinationWorker.ClaimedThisBoot(claimed, claimed), null);
        Check("l1-19-earlier-boot-claim-is-a-restart", !DestinationWorker.ClaimedThisBoot(claimed, claimed.AddMinutes(1)) && !DestinationWorker.ClaimedThisBoot(null, claimed), null);
        Check("l1-19-claim-unsaved-retry-respawns", Array.IndexOf(DestinationWorker.SpawnHoldReasons, DestinationWorker.ReasonClaimUnsaved) >= 0, null);

        // A refused offer read is retried for a while, then final as before.
        Check("l1-19-offer-forbidden-retried", !DestinationWorker.OfferForbiddenFinal(1) && !DestinationWorker.OfferForbiddenFinal(DestinationWorker.OfferForbiddenRetries - 1), null);
        Check("l1-19-offer-forbidden-final", DestinationWorker.OfferForbiddenFinal(DestinationWorker.OfferForbiddenRetries), null);

        // The source stops resolving a gone subject after 3 tries, a busy one after 20.
        Check("l1-19-missing-character-refused-on-the-third-try", !SourceWorker.ResolveGivesUp(2, "character-missing") && SourceWorker.ResolveGivesUp(3, "character-missing"), null);
        Check("l1-19-dead-character-and-missing-grid-are-gone", SourceWorker.ResolveGivesUp(3, "character-dead") && SourceWorker.ResolveGivesUp(3, "grid-missing"), null);
        Check("l1-19-controlled-character-waits-longer", !SourceWorker.ResolveGivesUp(19, "character-controlled") && SourceWorker.ResolveGivesUp(20, "character-controlled"), null);
        Check("l1-19-no-reason-waits-longer", !SourceWorker.ResolveGivesUp(3, "group-unresolved") && SourceWorker.ResolveGivesUp(20, "group-unresolved"), null);
        // L1-14 run 2: a grid that arrived here sits at SourceRetired with this
        // node as owner; sending it back proposes (the round trip).
        Check("l1-19-round-trip-proposes-from-source-retired-owned-here",
            SourceWorker.ProposableFrom("SourceOwns", "alpha", "alpha") &&
            SourceWorker.ProposableFrom("SourceRetired", "alpha", "alpha"), null);
        Check("l1-19-source-retired-elsewhere-does-not-propose",
            !SourceWorker.ProposableFrom("SourceRetired", "beta", "alpha") &&
            !SourceWorker.ProposableFrom("SourceRetired", "", "alpha") &&
            !SourceWorker.ProposableFrom("SourceFenced", "alpha", "alpha"), null);
        Check("l1-19-every-resolve-reason-is-holdable", Array.IndexOf(SourceWorker.ResolveHoldReasons, "character-missing") >= 0 && Array.IndexOf(SourceWorker.ResolveHoldReasons, "group-unresolved") >= 0, null);
    }

    /// <summary>
    /// L1-22 (L1-14 run 4): a parked character survives a restart. The book
    /// is durable across a reopen (the restart), and the keeper's rule
    /// protects what is here, restores only what this node owns at rest,
    /// never restores mid-transfer or without the Controller, and releases
    /// when the player arrives or the row moved away.
    /// </summary>
    private static void ParkedCharacters(string scratch)
    {
        var directory = Path.Combine(scratch, "l1-22-parked");
        if (Directory.Exists(directory))
        {
            Directory.Delete(directory, true);
        }

        var player = Hex(0x99);
        var book = new ParkedBook(directory);
        Check("l1-22-empty-book", book.All().Count == 0 && !book.Unreadable && !File.Exists(book.FilePath), book.FilePath);
        book.Put(new ParkedRecord
        {
            LogicalId = player, EntityId = 99360297666158293, Steam = 76561198000000002, Identity = 144115188075855897,
            Name = "heimdall-lab-player", Digest = new string('d', 64), Builder = Convert.ToBase64String(new byte[] { 1, 2, 3 }), ParkedUnixMs = 1796157748000
        });
        book.Put(new ParkedRecord { LogicalId = Hex(0x98), EntityId = 5, Steam = 7, Identity = 8 });

        // The restart: a new book over the same folder.
        var reopened = new ParkedBook(directory);
        var record = reopened.Find(player);
        Check("l1-22-survives-reopen", reopened.All().Count == 2 && record != null, reopened.All().Count.ToString(CultureInfo.InvariantCulture));
        Check("l1-22-record-fields",
              record != null && record.EntityId == 99360297666158293 && record.Steam == 76561198000000002 && record.Identity == 144115188075855897 &&
              record.Name == "heimdall-lab-player" && record.Digest == new string('d', 64) && record.Builder == "AQID" && record.ParkedUnixMs == 1796157748000,
              record == null ? "null" : record.EntityId + " " + record.Steam + " " + record.Builder);
        Check("l1-22-no-temp-left", !File.Exists(reopened.FilePath + ".tmp"), string.Empty);

        reopened.Put(new ParkedRecord { LogicalId = player, EntityId = 42, Steam = 76561198000000002, Identity = 144115188075855897 });
        Check("l1-22-put-replaces", new ParkedBook(directory).Find(player).EntityId == 42 && new ParkedBook(directory).All().Count == 2, string.Empty);
        Check("l1-22-remove", reopened.Remove(Hex(0x98)) && !reopened.Remove(Hex(0x98)) && new ParkedBook(directory).All().Count == 1, string.Empty);

        File.WriteAllText(reopened.FilePath, "{not json");
        var broken = new ParkedBook(directory);
        Check("l1-22-unreadable-restores-nothing", broken.Unreadable && broken.All().Count == 0, string.Empty);
        broken.Put(new ParkedRecord { LogicalId = player, EntityId = 7 });
        Check("l1-22-unreadable-then-written", !new ParkedBook(directory).Unreadable && new ParkedBook(directory).All().Count == 1, string.Empty);

        // The Controller's view, as the keeper reads it.
        var transport = new RoutedTransport();
        var answer = 200;
        var phase = "SourceRetired";
        var owner = "beta";
        transport.Route = (method, path, body) => answer == 200
            ? new BridgeResponse { Status = 200, Body = "{\"revision\":\"9\",\"phase\":\"" + phase + "\",\"owner_node\":\"" + owner + "\",\"owner_epoch\":\"4\",\"kind\":\"player\"}" }
            : new BridgeResponse { Status = answer, Body = "{\"error\":\"x\"}" };
        var client = new BridgeClient(TestCredential(), transport, null, 1, 1, 1000);
        var view = ParkedAuthority.From(client.Get("/v1/authority/" + player));
        Check("l1-22-view-read", view.Known && view.Phase == "SourceRetired" && view.OwnerNode == "beta" && transport.Calls[0] == "GET /v1/authority/" + player,
              view.Phase + " " + view.OwnerNode);
        answer = 404;
        Check("l1-22-view-404-unknown", !ParkedAuthority.From(client.Get("/v1/authority/" + player)).Known, string.Empty);
        answer = 503;
        Check("l1-22-view-503-unknown", !ParkedAuthority.From(client.Get("/v1/authority/" + player)).Known, string.Empty);

        Func<string, string, ParkedAuthority> at = (p, o) => new ParkedAuthority { Known = true, Phase = p, OwnerNode = o };
        var unknown = ParkedAuthority.Unknown();
        var cases = new[]
        {
            // present, controlled, view, expected, name
            Tuple.Create(true, true, at("SourceRetired", "beta"), ParkedAction.Release, "player-arrived"),
            Tuple.Create(true, true, unknown, ParkedAction.Release, "player-arrived-no-controller"),
            Tuple.Create(true, false, unknown, ParkedAction.Reapply, "here-no-controller"),
            Tuple.Create(false, false, unknown, ParkedAction.Wait, "gone-no-controller-never-restored"),
            Tuple.Create(false, false, at("SourceRetired", "beta"), ParkedAction.Restore, "gone-retired-here"),
            Tuple.Create(false, false, at("DestinationSaved", "beta"), ParkedAction.Restore, "gone-saved-here"),
            Tuple.Create(false, false, at("SourceOwns", "beta"), ParkedAction.Restore, "gone-owned-here"),
            Tuple.Create(false, false, at("ActivationStarted", "beta"), ParkedAction.Wait, "gone-arriving"),
            Tuple.Create(false, false, at("SourceFenced", "beta"), ParkedAction.Wait, "gone-leaving"),
            Tuple.Create(false, false, at("DestinationStaged", "beta"), ParkedAction.Wait, "gone-staged"),
            Tuple.Create(true, false, at("SourceRetired", "beta"), ParkedAction.Reapply, "here-retired-here"),
            Tuple.Create(true, false, at("SourceFenced", "beta"), ParkedAction.Reapply, "here-leaving"),
            Tuple.Create(true, false, at("SourceRetired", "alpha"), ParkedAction.Reapply, "here-owned-elsewhere-until-removed"),
            Tuple.Create(false, false, at("SourceRetired", "alpha"), ParkedAction.Release, "gone-owned-elsewhere"),
            Tuple.Create(false, false, at("DestinationGranted", "alpha"), ParkedAction.Release, "gone-granted-elsewhere")
        };
        foreach (var c in cases)
        {
            var action = ParkedBook.Decide(c.Item1, c.Item2, c.Item3, "beta");
            Check("l1-22-decide-" + c.Item5, action == c.Item4, action.ToString());
        }

        // Run 4's case end to end: recorded on beta, beta restarts, the
        // character is gone, the Controller says beta owns it retired.
        var run4 = new ParkedBook(directory).Find(player);
        Check("l1-22-run4-restored",
              run4 != null && ParkedBook.Decide(false, false, at("SourceRetired", "beta"), "beta") == ParkedAction.Restore, string.Empty);
    }

    /// <summary>A stand-in for the heimdall.conceal.v1 slot (CONCEALMENT.md 5.1): records every call.</summary>
    private sealed class FakeConceal
    {
        public readonly List<string> Calls = new List<string>();
        public readonly HashSet<long> Refuse = new HashSet<long>();
        public readonly HashSet<long> Concealed = new HashSet<long>();
        public readonly HashSet<long> Unsettled = new HashSet<long>();
        public readonly Dictionary<long, long> Live = new Dictionary<long, long>();
        public bool RenewFails;
        public int NearCount;
        private long _next = 100;

        public IDictionary<string, Delegate> Slot(bool complete)
        {
            var slot = new Dictionary<string, Delegate>(StringComparer.Ordinal);
            slot["lease"] = new Func<long, string, string, int, bool, long>((id, holder, reason, seconds, reveal) =>
            {
                Calls.Add("lease " + id + " " + holder + " " + reason + " " + seconds + " " + (reveal ? "reveal" : "keep"));
                if (Refuse.Contains(id)) return 0L;
                if (reveal) Concealed.Remove(id);
                var token = ++_next;
                Live[token] = id;
                return token;
            });
            slot["renew"] = new Func<long, int, bool>((token, seconds) =>
            {
                Calls.Add("renew " + token + " " + seconds);
                return !RenewFails && Live.ContainsKey(token);
            });
            slot["release"] = new Func<long, bool>(token =>
            {
                Calls.Add("release " + token);
                return Live.Remove(token);
            });
            slot["isConcealed"] = new Func<long, bool>(id => Concealed.Contains(id));
            slot["isSettled"] = new Func<long, bool>(id => !Unsettled.Contains(id));
            if (complete)
            {
                slot["revealNear"] = new Func<double, double, double, double, string, int>((x, y, z, radius, reason) =>
                {
                    Calls.Add("revealNear " + x + "," + y + "," + z + " " + radius + " " + reason);
                    return NearCount;
                });
            }

            return slot;
        }

        public int Count(string prefix)
        {
            return Calls.FindAll(call => call.StartsWith(prefix, StringComparison.Ordinal)).Count;
        }
    }

    /// <summary>
    /// L1-24: the transfer side of concealment. Absent slot = nothing happens
    /// (as before L1-24); present = leases taken, renewed, released and retried
    /// per CONCEALMENT.md 5.2.
    /// </summary>
    private static void ConcealLeasesRules()
    {
        long now = 1000000;
        var events = new List<string>();
        Action<string, string[]> write = (name, pairs) => events.Add(name + " " + string.Join(" ", pairs));
        Func<long> clock = () => now;
        Func<long, bool> all = id => true;

        // Absent: no slot calls, no events, every answer is "proceed as before".
        object data = null;
        var absent = new ConcealLeases("heimdall.fence", () => data, write, clock);
        var hold = absent.Hold(7, "transfer", true, now + 600000);
        absent.Track("fence", new HashSet<long> { 7, 8 }, all);
        absent.Pump(all, true);
        absent.Unwant(7, "test");
        Check("l1-24-absent-is-today",
              !absent.Present && hold == ConcealHold.Absent && absent.Settled(new long[] { 7, 8 }) &&
              absent.RevealNear(0, 0, 0, 1000, "arrival") == 0 && events.Count == 0,
              hold + " events=" + events.Count);

        // Load order: the slot appears later and is found on the next call.
        var fake = new FakeConceal();
        data = fake.Slot(true);
        Check("l1-24-late-slot-found", absent.Present && events.Count == 1 && events[0].StartsWith("conceal-slot ", StringComparison.Ordinal) &&
              events[0].Contains("present"), string.Join("|", events.ToArray()));

        // Unusable slot shapes are not concealment: logged once, treated as absent.
        events.Clear();
        object wrong = "not a map";
        var mistyped = new ConcealLeases("heimdall.fence", () => wrong, write, clock);
        var first = mistyped.Present;
        var second = mistyped.Present;
        Check("l1-24-wrong-shape-absent", !first && !second && events.Count == 1 && events[0].Contains("unusable") &&
              mistyped.Hold(1, "transfer", true, 0) == ConcealHold.Absent, string.Join("|", events.ToArray()));
        events.Clear();
        object partial = new FakeConceal().Slot(false);
        var incomplete = new ConcealLeases("heimdall.fence", () => partial, write, clock);
        Check("l1-24-missing-delegate-absent", !incomplete.Present && events.Count == 1 && events[0].Contains("revealNear"),
              string.Join("|", events.ToArray()));

        // The source: lease with reveal at the resolve, held for the transfer.
        fake = new FakeConceal();
        object live = fake.Slot(true);
        fake.Concealed.Add(10);
        var fence = new ConcealLeases("heimdall.fence", () => live, write, clock);
        hold = fence.Hold(10, "transfer", true, now + 600000);
        Check("l1-24-source-leased-revealed",
              hold == ConcealHold.Leased && fake.Calls.Contains("lease 10 heimdall.fence transfer 120 reveal") &&
              !fake.Concealed.Contains(10) && fence.TokenOf(10) != 0,
              string.Join("|", fake.Calls.ToArray()));

        // The export waits for settled.
        fake.Unsettled.Add(11);
        var waiting = !fence.Settled(new long[] { 10, 11 });
        fake.Unsettled.Remove(11);
        Check("l1-24-capture-waits-settled", waiting && fence.Settled(new long[] { 10, 11 }), waiting.ToString());

        // Fencing turns the timed transfer want into an open-ended fence want,
        // with no second lease.
        var leasesBefore = fake.Count("lease ");
        var fenced = new HashSet<long> { 10, 12 };
        fence.Track("fence", fenced, all);
        Check("l1-24-fence-takes-over",
              fake.Count("lease ") == leasesBefore + 1 && fake.Calls.Contains("lease 12 heimdall.fence fence 120 reveal") &&
              fence.Wants(10) && fence.Wants(12),
              string.Join("|", fake.Calls.ToArray()));

        // A fenced original past the transfer's 10 minutes stays leased (destination killed).
        now += 11 * 60 * 1000;
        fence.Pump(all, true);
        Check("l1-24-fenced-original-stays", fence.Wants(10) && fence.Wants(12) && fake.Count("release ") == 0 &&
              fake.Count("renew ") >= 2, string.Join("|", fake.Calls.ToArray()));

        // Rollback or abandon: the fence goes, the lease is released.
        var token12 = fence.TokenOf(12);
        fence.Track("fence", new HashSet<long> { 10 }, all);
        Check("l1-24-unfenced-released", !fence.Wants(12) && fake.Calls.Contains("release " + token12) && fence.Wants(10),
              string.Join("|", fake.Calls.ToArray()));

        // A timed transfer want that is never fenced expires and is released.
        fence.Hold(20, "transfer", true, now + 600000);
        var token20 = fence.TokenOf(20);
        now += 600001;
        fence.Pump(all, true);
        Check("l1-24-unfenced-transfer-expires", !fence.Wants(20) && fake.Calls.Contains("release " + token20),
              string.Join("|", fake.Calls.ToArray()));

        // Renewal: a lease the slot says has ended is taken again, with reveal.
        fake.Calls.Clear();
        fake.RenewFails = true;
        now += ConcealLeases.RenewEveryMs;
        fence.Pump(all, true);
        fake.RenewFails = false;
        Check("l1-24-lapsed-lease-retaken", fake.Count("renew ") == 1 && fake.Calls.Contains("lease 10 heimdall.fence fence 120 reveal") &&
              events.Exists(line => line.StartsWith("conceal-lease-lapsed", StringComparison.Ordinal)),
              string.Join("|", fake.Calls.ToArray()));

        // Pump is rate limited to once a second unless forced.
        fake.Calls.Clear();
        now += ConcealLeases.RenewEveryMs;
        fence.Pump(all, false);
        var renewedOnce = fake.Count("renew ");
        fence.Pump(all, false);
        Check("l1-24-pump-rate-limited", renewedOnce == 1 && fake.Count("renew ") == 1, renewedOnce.ToString(CultureInfo.InvariantCulture));

        // A refused lease is refused (the resolve refuses) and retried by Pump, logged once.
        events.Clear();
        fake.Refuse.Add(30);
        hold = fence.Hold(30, "fence", true, 0);
        fence.Pump(all, true);
        fence.Pump(all, true);
        var refusedLogs = events.FindAll(line => line.StartsWith("conceal-lease-refused", StringComparison.Ordinal)).Count;
        fake.Refuse.Remove(30);
        fence.Pump(all, true);
        Check("l1-24-refused-retried", hold == ConcealHold.Refused && refusedLogs == 1 && fence.TokenOf(30) != 0,
              hold + " logs=" + refusedLogs);

        // A grid that left the world (retired) drops its want without a slot call.
        fake.Calls.Clear();
        fence.Pump(id => id != 30, true);
        Check("l1-24-gone-grid-dropped", !fence.Wants(30) && fake.Count("release ") == 0, string.Join("|", fake.Calls.ToArray()));

        // Track skips grids not in the world (characters, retired) entirely.
        fake.Calls.Clear();
        fence.Track("fence", new HashSet<long> { 10, 40 }, id => id != 40);
        Check("l1-24-track-skips-non-grids", !fence.Wants(40) && fake.Count("lease 40") == 0, string.Join("|", fake.Calls.ToArray()));

        // The destination: an arrival is leased without reveal, released at its save.
        var destination = new ConcealLeases("heimdall.destination", () => live, write, clock);
        destination.Hold(50, "arrival", false, 0);
        destination.Hold(51, "arrival", false, 0);
        var token50 = destination.TokenOf(50);
        now += 15 * 60 * 1000;
        destination.Pump(all, true);
        var keptUnsaved = destination.Wants(50) && destination.Wants(51);
        destination.Unwant(50, "saved");
        destination.Unwant(51, "saved");
        Check("l1-24-arrival-until-saved",
              fake.Calls.Contains("lease 50 heimdall.destination arrival 120 keep") && keptUnsaved &&
              fake.Calls.Contains("release " + token50) && destination.Count == 0,
              string.Join("|", fake.Calls.ToArray()));

        // Instant arrival: revealNear forwarded and logged every time, with its count.
        events.Clear();
        fake.NearCount = 0;
        var none = destination.RevealNear(1, 2, 3, 1000, "arrival");
        fake.NearCount = 2;
        var two = destination.RevealNear(1, 2, 3, 1000, "parked-restore");
        Check("l1-24-reveal-near", none == 0 && two == 2 && fake.Calls.Contains("revealNear 1,2,3 1000 parked-restore") &&
              events.Count == 2 && events[0].Contains("revealed 0") && events[1].Contains("revealed 2") &&
              events[1].StartsWith("conceal-reveal-near", StringComparison.Ordinal),
              string.Join("|", events.ToArray()));

        // L1-25: the lease line says whether the group was concealed when leased.
        events.Clear();
        fake.Concealed.Add(70);
        destination.Hold(70, "transfer", true, 0);
        destination.Hold(71, "transfer", true, 0);
        Check("l1-25-lease-was-concealed",
              events.Exists(line => line.StartsWith("conceal-lease ", StringComparison.Ordinal) && line.Contains("id 70 ") && line.EndsWith("wasConcealed true", StringComparison.Ordinal)) &&
              events.Exists(line => line.StartsWith("conceal-lease ", StringComparison.Ordinal) && line.Contains("id 71 ") && line.EndsWith("wasConcealed false", StringComparison.Ordinal)),
              string.Join("|", events.ToArray()));

        // L1-25 lab watch: a line per change, a beat for each id, rate limited, read only.
        events.Clear();
        fake.Calls.Clear();
        var watcher = new ConcealLeases("heimdall.fence", () => live, write, clock);
        fake.Concealed.Add(80);
        fake.Unsettled.Add(81);
        Func<long, bool> notGone = id => id != 82;
        watcher.Watch(new long[] { 80, 81, 82 }, notGone, 60000);
        var firstLines = events.FindAll(line => line.StartsWith("conceal-watch", StringComparison.Ordinal));
        watcher.Watch(new long[] { 80, 81, 82 }, notGone, 60000);
        var rateLimited = events.FindAll(line => line.StartsWith("conceal-watch", StringComparison.Ordinal)).Count == firstLines.Count;
        now += 2000;
        fake.Concealed.Remove(80);
        watcher.Watch(new long[] { 80, 81, 82 }, notGone, 60000);
        var changeLines = events.FindAll(line => line.StartsWith("conceal-watch", StringComparison.Ordinal)).Count - firstLines.Count;
        now += 60000;
        watcher.Watch(new long[] { 80, 81, 82 }, notGone, 60000);
        var beatLines = events.FindAll(line => line.Contains("why beat")).Count;
        Check("l1-25-watch",
              firstLines.Count == 3 && firstLines[0].Contains("state concealed") && firstLines[1].Contains("state revealed") &&
              firstLines[2].Contains("state gone") && rateLimited && changeLines == 1 && beatLines == 3 &&
              fake.Count("lease ") == 0 && fake.Count("release ") == 0,
              string.Join("|", events.ToArray()));

        HashSet<string> words;
        var parsed = ConcealLeases.WatchIds(" 123, fenced ,456,,arrivals", out words);
        HashSet<string> noWords;
        var nothing = ConcealLeases.WatchIds(null, out noWords);
        Check("l1-25-watch-ids",
              parsed.Length == 2 && parsed[0] == 123 && parsed[1] == 456 && words.Contains("fenced") && words.Contains("ARRIVALS") &&
              nothing.Length == 0 && noWords.Count == 0,
              string.Join(",", Array.ConvertAll(parsed, v => v.ToString(CultureInfo.InvariantCulture))));

        // An open-ended want is never shortened by a later timed one.
        destination.Hold(60, "arrival", false, 0);
        destination.Hold(60, "transfer", true, now + 1);
        now += 2;
        destination.Pump(all, true);
        Check("l1-24-open-ended-not-shortened", destination.Wants(60), destination.Count.ToString(CultureInfo.InvariantCulture));
    }

    private static int Main(string[] args)
    {
        if (args.Length < 3)
        {
            Console.Error.WriteLine("usage: HeimdallBridgeClientTests <fixture-dir> <scratch> <summary.json> [--controller <url> --operator-token-file <path>]");
            return 2;
        }

        var fixtureDirectory = args[0];
        var scratch = args[1];
        var summary = args[2];
        string controller = null;
        string operatorToken = null;
        for (var index = 3; index + 1 < args.Length; index += 2)
        {
            if (args[index] == "--controller")
            {
                controller = args[index + 1];
            }
            else if (args[index] == "--operator-token-file")
            {
                operatorToken = File.ReadAllText(args[index + 1]).Trim();
            }
        }

        Directory.CreateDirectory(scratch);
        FixtureParity(Path.Combine(fixtureDirectory, "transfer-command.fixture.json"));
        CredentialParsing();
        RequestIds();
        GrantProjection(fixtureDirectory);
        RetryRules();
        PayloadContainer();
        RestartedDestinationAndMissingSubject(scratch);
        RefusedAcknowledge(scratch);
        ParkedCharacters(scratch);
        ConcealLeasesRules();
        SessionMismatch(fixtureDirectory, scratch);
        if (controller != null)
        {
            try
            {
                AgainstController(controller, operatorToken, scratch);
                JoinedTransfer(controller, operatorToken, scratch);
                HoldReview(controller, operatorToken, scratch);
            }
            catch (Exception error)
            {
                Check("controller-integration", false, error.ToString());
            }
        }
        else
        {
            Lines.Add("skip controller-integration (no --controller)");
        }

        File.WriteAllText(summary, Json.Serialize(new Dictionary<string, object>
        {
            { "schema", "heimdall.bridge-client-tests.v1" },
            { "cases", Lines.Count },
            { "failures", _failures },
            { "passed", _failures == 0 },
            { "controller", controller ?? string.Empty },
            { "results", Lines }
        }), new UTF8Encoding(false));
        foreach (var line in Lines)
        {
            Console.WriteLine(line);
        }

        Console.WriteLine("bridge-client-tests cases=" + Lines.Count + " failures=" + _failures);
        return _failures == 0 ? 0 : 1;
    }
}

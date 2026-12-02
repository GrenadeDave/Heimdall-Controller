using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;
using Heimdall.Native.Destination;

/// <summary>
/// Offline proof for the F16 destination activation guard. It compiles the
/// shipped ActivationGrant.cs and exercises exactly the comparison the plugin
/// runs before CreateFromObjectBuilderAndAdd. No engine and no grid are needed.
/// </summary>
internal static class ActivationGrantTests
{
    private static int _failures;
    private static readonly List<string> Lines = new List<string>();

    private static void Check(string name, bool condition, string detail)
    {
        if (!condition)
        {
            _failures++;
        }

        Lines.Add(
            (condition ? "pass " : "fail ") + name +
            (string.IsNullOrEmpty(detail) ? string.Empty : " detail=" + detail));
    }

    private static string Field(IDictionary<string, object> data, string key)
    {
        object value;
        return data.TryGetValue(key, out value) && value != null
            ? Convert.ToString(value, CultureInfo.InvariantCulture)
            : string.Empty;
    }

    private static ActivationScope ScopeFrom(IDictionary<string, object> data)
    {
        return new ActivationScope
        {
            Schema = Field(data, "schema"),
            AttemptKey = Field(data, "attemptKey"),
            LogicalGridId = Field(data, "logicalGridId"),
            DestinationNode = Field(data, "destinationNode"),
            PayloadSha256 = Field(data, "payloadSha256"),
            StructuralSha256 = Field(data, "structuralSha256")
        };
    }

    private static ActivationScope CopyScope(ActivationScope scope)
    {
        return new ActivationScope
        {
            Schema = scope.Schema,
            AttemptKey = scope.AttemptKey,
            LogicalGridId = scope.LogicalGridId,
            DestinationNode = scope.DestinationNode,
            PayloadSha256 = scope.PayloadSha256,
            StructuralSha256 = scope.StructuralSha256
        };
    }

    private static Dictionary<string, object> CopyGrant(IDictionary<string, object> data)
    {
        var copy = new Dictionary<string, object>();
        foreach (var pair in data)
        {
            copy[pair.Key] = pair.Value;
        }

        return copy;
    }

    private static string Reason(ActivationGrant grant, ActivationScope scope)
    {
        var result = ActivationGrantValidator.Validate(grant, scope);
        return result.Allowed ? string.Empty : result.Reason;
    }

    private static int Main(string[] args)
    {
        if (args.Length < 2)
        {
            Console.WriteLine("usage: HeimdallActivationGrantTests <fixture.json> <summary.json>");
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
        var grantData = fixture["grant"] as Dictionary<string, object>;
        var scopeData = fixture["scope"] as Dictionary<string, object>;
        if (grantData == null || scopeData == null)
        {
            Console.WriteLine("fixture must contain grant and scope objects");
            return 2;
        }

        var grant = ActivationGrant.FromDictionary(grantData);
        var scope = ScopeFrom(scopeData);

        Check("grant-parses", grant != null && grant.Schema == ActivationGrant.SchemaName, grant == null ? "null" : grant.Schema);
        Check("fixture-grant-is-granted", grant != null && grant.State == ActivationGrant.StateGranted, grant == null ? "null" : grant.State);
        Check("positive-allowed", Reason(grant, scope) == string.Empty, Reason(grant, scope));
        Check("attempt-key-canonical", grant != null && grant.AttemptKey == scope.AttemptKey, grant == null ? "null" : grant.AttemptKey);

        var wrongAttempt = CopyScope(scope);
        wrongAttempt.AttemptKey = scope.AttemptKey.Replace(":alpha:", ":gamma:");
        Check("wrong-attempt", Reason(grant, wrongAttempt) == ActivationGrantValidator.ReasonGrantAttempt, Reason(grant, wrongAttempt));

        var wrongGrid = CopyScope(scope);
        wrongGrid.LogicalGridId = "0" + scope.LogicalGridId.Substring(1);
        Check("wrong-logical-grid", Reason(grant, wrongGrid) == ActivationGrantValidator.ReasonGrantLogicalGrid, Reason(grant, wrongGrid));

        var wrongDestination = CopyScope(scope);
        wrongDestination.DestinationNode = "gamma";
        Check("wrong-destination", Reason(grant, wrongDestination) == ActivationGrantValidator.ReasonGrantDestination, Reason(grant, wrongDestination));

        var wrongPayload = CopyScope(scope);
        wrongPayload.PayloadSha256 = "1" + scope.PayloadSha256.Substring(1);
        Check("wrong-payload-digest", Reason(grant, wrongPayload) == ActivationGrantValidator.ReasonGrantPayloadDigest, Reason(grant, wrongPayload));

        var wrongStructure = CopyScope(scope);
        wrongStructure.StructuralSha256 = "1" + scope.StructuralSha256.Substring(1);
        Check("wrong-structure-digest", Reason(grant, wrongStructure) == ActivationGrantValidator.ReasonGrantStructureDigest, Reason(grant, wrongStructure));

        var missingAttempt = CopyScope(scope);
        missingAttempt.AttemptKey = string.Empty;
        Check("missing-scope-attempt", Reason(grant, missingAttempt) == ActivationGrantValidator.ReasonScopeAttemptMissing, Reason(grant, missingAttempt));

        var malformedPayload = CopyScope(scope);
        malformedPayload.PayloadSha256 = scope.PayloadSha256.Substring(1);
        Check("malformed-scope-payload", Reason(grant, malformedPayload) == ActivationGrantValidator.ReasonScopePayloadMalformed, Reason(grant, malformedPayload));

        Check("null-grant", Reason(null, scope) == ActivationGrantValidator.ReasonGrantMissing, Reason(null, scope));
        Check("null-scope", Reason(grant, null) == ActivationGrantValidator.ReasonScopeMissing, Reason(grant, null));

        var wrongPhase = CopyGrant(grantData);
        wrongPhase["phase"] = "DestinationGranted";
        Check(
            "wrong-phase",
            Reason(ActivationGrant.FromDictionary(wrongPhase), scope) == ActivationGrantValidator.ReasonGrantPhase,
            Reason(ActivationGrant.FromDictionary(wrongPhase), scope));

        var refused = CopyGrant(grantData);
        refused["state"] = "refused";
        refused["reason"] = "payload-released";
        Check(
            "refused-state",
            Reason(ActivationGrant.FromDictionary(refused), scope) == ActivationGrantValidator.ReasonGrantRefused,
            Reason(ActivationGrant.FromDictionary(refused), scope));

        var released = CopyGrant(grantData);
        released["payloadState"] = "missing";
        Check(
            "payload-released",
            Reason(ActivationGrant.FromDictionary(released), scope) == ActivationGrantValidator.ReasonGrantPayloadReleased,
            Reason(ActivationGrant.FromDictionary(released), scope));

        var wrongSchema = CopyGrant(grantData);
        wrongSchema["schema"] = "heimdall.activation-grant.v0";
        Check(
            "wrong-schema",
            Reason(ActivationGrant.FromDictionary(wrongSchema), scope) == ActivationGrantValidator.ReasonGrantSchema,
            Reason(ActivationGrant.FromDictionary(wrongSchema), scope));

        var claimDirectory = Path.Combine(
            Path.GetDirectoryName(Path.GetFullPath(summaryPath)) ?? ".",
            "claim-" + Guid.NewGuid().ToString("N"));
        var claims = new ActivationClaimStore(claimDirectory, scope.AttemptKey);
        Check("claim-first-allowed", claims.TryClaim(scope.PayloadSha256), claims.LastReason);
        Check("claim-file-created", claims.HasClaim(), claims.ClaimPath);
        Check("claim-attempt-recorded", claims.ClaimedAttempt() == scope.AttemptKey, claims.ClaimedAttempt());
        Check("claim-second-refused", !claims.TryClaim(scope.PayloadSha256), claims.LastReason);
        Check(
            "claim-second-reason",
            claims.LastReason == ActivationClaimStore.ReasonAlreadyDispatched,
            claims.LastReason);
        var reopened = new ActivationClaimStore(claimDirectory, scope.AttemptKey);
        Check("claim-survives-reopen", !reopened.TryClaim(scope.PayloadSha256), reopened.LastReason);
        var noPath = new ActivationClaimStore(string.Empty, scope.AttemptKey);
        Check(
            "claim-needs-channel",
            !noPath.TryClaim(scope.PayloadSha256) && noPath.LastReason == ActivationClaimStore.ReasonClaimPathMissing,
            noPath.LastReason);

        foreach (var line in Lines)
        {
            Console.WriteLine(line);
        }

        var summary = new Dictionary<string, object>
        {
            { "schema", "heimdall.activation-grant-tests.v1" },
            { "fixture", fixturePath },
            { "cases", Lines.Count },
            { "failures", _failures },
            { "passed", _failures == 0 },
            { "results", Lines }
        };
        File.WriteAllText(summaryPath, serializer.Serialize(summary), new UTF8Encoding(false));
        Console.WriteLine(
            "activation-grant-tests cases=" + Lines.Count.ToString(CultureInfo.InvariantCulture) +
            " failures=" + _failures.ToString(CultureInfo.InvariantCulture));
        return _failures == 0 ? 0 : 1;
    }
}

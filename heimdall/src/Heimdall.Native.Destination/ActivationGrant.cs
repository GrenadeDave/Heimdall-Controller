using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;

namespace Heimdall.Native.Destination
{
    /// <summary>
    /// The activation grant the Rust Controller derives from committed authority
    /// state. It is not a request and it is not an envelope: the destination must
    /// match every scope field before the engine is asked to create a grid.
    ///
    /// F16 boundary: this guard can prove that the grant names this attempt, this
    /// logical grid, this destination node and these payload/structure digests. It
    /// cannot prove the destination's live world session or boot generation,
    /// because Sandbox.Game exposes no stable API that returns them to a plugin.
    /// Those two terms remain a documented engine hook, not an inferred check.
    /// </summary>
    public sealed class ActivationGrant
    {
        public const string SchemaName = "heimdall.activation-grant.v1";
        public const string AttemptSchema = "heimdall-attempt.v1";
        public const string PhaseActivationStarted = "ActivationStarted";
        public const string StateGranted = "granted";
        public const string PayloadRetained = "retained";

        public string Schema;
        public string State;
        public string Reason;
        public string ClusterId;
        public string LogicalGridId;
        public string Revision;
        public string Phase;
        public string OwnerNode;
        public string OwnerEpoch;
        public string AttemptKey;
        public string SourceNode;
        public string SourceWorld;
        public string SourceSession;
        public string SourceLocalEntity;
        public string DestinationNode;
        public string DestinationWorld;
        public string DestinationSession;
        public string PayloadSha256;
        public string StructuralSha256;
        public string PayloadState;

        /// <summary>
        /// L1-19: set only when a later session of the destination node reads
        /// the grant after the Controller re-granted it (its revoked
        /// predecessor never saved). That session then acts for
        /// <see cref="DestinationSession"/>.
        /// </summary>
        public string SuccessorSession;

        public static ActivationGrant FromJson(string json)
        {
            if (string.IsNullOrEmpty(json))
            {
                return null;
            }

            var data = new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(json);
            return FromDictionary(data);
        }

        public static ActivationGrant FromDictionary(IDictionary<string, object> data)
        {
            if (data == null)
            {
                return null;
            }

            return new ActivationGrant
            {
                Schema = Field(data, "schema"),
                State = Field(data, "state"),
                Reason = Field(data, "reason"),
                ClusterId = Field(data, "clusterId"),
                LogicalGridId = Field(data, "logicalGridId"),
                Revision = Field(data, "revision"),
                Phase = Field(data, "phase"),
                OwnerNode = Field(data, "ownerNode"),
                OwnerEpoch = Field(data, "ownerEpoch"),
                AttemptKey = Field(data, "attemptKey"),
                SourceNode = Field(data, "sourceNode"),
                SourceWorld = Field(data, "sourceWorld"),
                SourceSession = Field(data, "sourceSession"),
                SourceLocalEntity = Field(data, "sourceLocalEntity"),
                DestinationNode = Field(data, "destinationNode"),
                DestinationWorld = Field(data, "destinationWorld"),
                DestinationSession = Field(data, "destinationSession"),
                PayloadSha256 = Field(data, "payloadSha256"),
                StructuralSha256 = Field(data, "structuralSha256"),
                PayloadState = Field(data, "payloadState"),
                SuccessorSession = Field(data, "successorSession")
            };
        }

        private static string Field(IDictionary<string, object> data, string key)
        {
            object value;
            return data.TryGetValue(key, out value) && value != null
                ? Convert.ToString(value, CultureInfo.InvariantCulture)
                : string.Empty;
        }
    }

    /// <summary>
    /// What this destination instance is asking permission for: the exact attempt,
    /// logical grid, destination node and the digests it computed from the payload
    /// it is about to hand to the engine.
    /// </summary>
    public sealed class ActivationScope
    {
        public const string SchemaName = "heimdall.activation-scope.v1";

        public string Schema;
        public string AttemptKey;
        public string LogicalGridId;
        public string DestinationNode;
        public string PayloadSha256;
        public string StructuralSha256;
    }

    public sealed class ActivationGrantValidationResult
    {
        public bool Allowed;
        public string Reason;
        public string GrantReason;
    }

    /// <summary>
    /// Fail-closed comparison of a committed grant against this destination's
    /// scope. Every term is required; an absent field is refused rather than
    /// skipped, so an older envelope cannot slip past the guard.
    /// </summary>
    public static class ActivationGrantValidator
    {
        public const string ReasonScopeMissing = "scope-missing";
        public const string ReasonScopeAttemptMissing = "scope-attempt-missing";
        public const string ReasonScopeGridMissing = "scope-logical-grid-missing";
        public const string ReasonScopeDestinationMissing = "scope-destination-missing";
        public const string ReasonScopePayloadMalformed = "scope-payload-digest-malformed";
        public const string ReasonScopeStructureMalformed = "scope-structure-digest-malformed";
        public const string ReasonGrantMissing = "grant-missing";
        public const string ReasonGrantMalformed = "grant-malformed";
        public const string ReasonGrantSchema = "grant-schema";
        public const string ReasonGrantRefused = "grant-refused";
        public const string ReasonGrantPhase = "grant-phase";
        public const string ReasonGrantAttempt = "grant-attempt";
        public const string ReasonGrantLogicalGrid = "grant-logical-grid";
        public const string ReasonGrantDestination = "grant-destination";
        public const string ReasonGrantPayloadReleased = "grant-payload-released";
        public const string ReasonGrantPayloadDigest = "grant-payload-digest";
        public const string ReasonGrantStructureDigest = "grant-structure-digest";

        public static ActivationGrantValidationResult Validate(
            ActivationGrant grant,
            ActivationScope scope)
        {
            var result = new ActivationGrantValidationResult();
            if (scope == null)
            {
                result.Reason = ReasonScopeMissing;
                return result;
            }

            if (string.IsNullOrEmpty(scope.AttemptKey))
            {
                result.Reason = ReasonScopeAttemptMissing;
                return result;
            }

            if (!IsHex32(scope.LogicalGridId))
            {
                result.Reason = ReasonScopeGridMissing;
                return result;
            }

            if (string.IsNullOrEmpty(scope.DestinationNode))
            {
                result.Reason = ReasonScopeDestinationMissing;
                return result;
            }

            if (!IsSha256(scope.PayloadSha256))
            {
                result.Reason = ReasonScopePayloadMalformed;
                return result;
            }

            if (!IsSha256(scope.StructuralSha256))
            {
                result.Reason = ReasonScopeStructureMalformed;
                return result;
            }

            if (grant == null)
            {
                result.Reason = ReasonGrantMissing;
                return result;
            }

            if (!string.Equals(grant.Schema, ActivationGrant.SchemaName, StringComparison.Ordinal))
            {
                result.Reason = ReasonGrantSchema;
                return result;
            }

            if (!string.Equals(grant.State, ActivationGrant.StateGranted, StringComparison.Ordinal))
            {
                result.GrantReason = grant.Reason;
                result.Reason = ReasonGrantRefused;
                return result;
            }

            if (!string.Equals(
                grant.Phase,
                ActivationGrant.PhaseActivationStarted,
                StringComparison.Ordinal))
            {
                result.Reason = ReasonGrantPhase;
                return result;
            }

            if (!string.Equals(grant.AttemptKey, scope.AttemptKey, StringComparison.Ordinal))
            {
                result.Reason = ReasonGrantAttempt;
                return result;
            }

            if (!SameHex(grant.LogicalGridId, scope.LogicalGridId, 32))
            {
                result.Reason = ReasonGrantLogicalGrid;
                return result;
            }

            if (!string.Equals(grant.DestinationNode, scope.DestinationNode, StringComparison.Ordinal))
            {
                result.Reason = ReasonGrantDestination;
                return result;
            }

            if (!string.Equals(
                grant.PayloadState,
                ActivationGrant.PayloadRetained,
                StringComparison.Ordinal))
            {
                result.Reason = ReasonGrantPayloadReleased;
                return result;
            }

            if (!SameHex(grant.PayloadSha256, scope.PayloadSha256, 64))
            {
                result.Reason = ReasonGrantPayloadDigest;
                return result;
            }

            if (!SameHex(grant.StructuralSha256, scope.StructuralSha256, 64))
            {
                result.Reason = ReasonGrantStructureDigest;
                return result;
            }

            result.Allowed = true;
            result.Reason = string.Empty;
            return result;
        }

        public static bool IsHex32(string value)
        {
            return IsHex(value, 32);
        }

        public static bool IsSha256(string value)
        {
            return IsHex(value, 64);
        }

        public static bool IsHex(string value, int length)
        {
            if (string.IsNullOrEmpty(value) || value.Length != length)
            {
                return false;
            }

            foreach (var character in value)
            {
                var digit = (character >= '0' && character <= '9')
                    || (character >= 'a' && character <= 'f')
                    || (character >= 'A' && character <= 'F');
                if (!digit)
                {
                    return false;
                }
            }

            return true;
        }

        private static bool SameHex(string left, string right, int length)
        {
            return IsHex(left, length)
                && IsHex(right, length)
                && string.Equals(left, right, StringComparison.OrdinalIgnoreCase);
        }
    }

    /// <summary>
    /// One durable claim per destination channel. It is written before the engine
    /// call so a restart cannot dispatch the same attempt twice. The claim is
    /// deliberately conservative: an existing claim refuses every further spawn
    /// in this channel, because no durable spawn receipt exists yet to prove the
    /// earlier attempt did or did not reach the engine.
    /// </summary>
    public sealed class ActivationClaimStore
    {
        public const string SchemaName = "heimdall.activation-claim.v1";
        public const string ReasonAlreadyDispatched = "already-dispatched";
        public const string ReasonClaimPathMissing = "claim-path-missing";
        public const string ReasonClaimWriteFailed = "claim-write-failed";

        private readonly string _path;
        private readonly string _attemptKey;
        private string _lastReason = string.Empty;

        public ActivationClaimStore(string directory, string attemptKey)
        {
            _attemptKey = attemptKey ?? string.Empty;
            _path = string.IsNullOrEmpty(directory)
                ? string.Empty
                : Path.Combine(directory, "activation-claim.json");
        }

        public string ClaimPath
        {
            get { return _path; }
        }

        public string LastReason
        {
            get { return _lastReason; }
        }

        /// <summary>
        /// Operator retry after a refused spawn whose copy was closed: the claim
        /// is moved aside (kept as evidence), so the attempt can be claimed once
        /// more. Only the hold-review path calls this.
        /// </summary>
        public bool Release(string note)
        {
            if (_path.Length == 0 || !File.Exists(_path))
            {
                return false;
            }

            var aside = _path + ".released-" + DateTime.UtcNow.ToString("yyyyMMddHHmmssfff", System.Globalization.CultureInfo.InvariantCulture);
            File.Move(_path, aside);
            return true;
        }

        public bool HasClaim()
        {
            return _path.Length > 0 && File.Exists(_path);
        }

        /// <summary>L1-19: when the claim was written (UTC), or null if there is none or it cannot be read.</summary>
        public DateTime? ClaimedUtc()
        {
            if (!HasClaim())
            {
                return null;
            }

            try
            {
                var data = new JavaScriptSerializer()
                    .Deserialize<Dictionary<string, object>>(File.ReadAllText(_path));
                DateTime claimed;
                return data != null && data.ContainsKey("claimedUtc") &&
                       DateTime.TryParse(
                           Convert.ToString(data["claimedUtc"], CultureInfo.InvariantCulture),
                           CultureInfo.InvariantCulture,
                           DateTimeStyles.RoundtripKind,
                           out claimed)
                    ? claimed.ToUniversalTime()
                    : (DateTime?)null;
            }
            catch (Exception)
            {
                return null;
            }
        }

        public string ClaimedAttempt()
        {
            if (!HasClaim())
            {
                return string.Empty;
            }

            try
            {
                var data = new JavaScriptSerializer()
                    .Deserialize<Dictionary<string, object>>(File.ReadAllText(_path));
                return data != null && data.ContainsKey("attemptKey")
                    ? Convert.ToString(data["attemptKey"], CultureInfo.InvariantCulture)
                    : string.Empty;
            }
            catch (Exception)
            {
                return string.Empty;
            }
        }

        public bool TryClaim(string payloadSha256)
        {
            _lastReason = string.Empty;
            if (_path.Length == 0)
            {
                _lastReason = ReasonClaimPathMissing;
                return false;
            }

            if (HasClaim())
            {
                _lastReason = ReasonAlreadyDispatched;
                return false;
            }

            try
            {
                var directory = Path.GetDirectoryName(_path);
                if (!string.IsNullOrEmpty(directory))
                {
                    Directory.CreateDirectory(directory);
                }

                var record = new Dictionary<string, object>
                {
                    { "schema", SchemaName },
                    { "attemptKey", _attemptKey },
                    { "payloadSha256", payloadSha256 ?? string.Empty },
                    { "claimedUtc", DateTime.UtcNow.ToString("o", CultureInfo.InvariantCulture) }
                };
                // Exclusive and durable: the claim is flushed to disk before it
                // is published, and an existing claim is never overwritten.
                if (!StagingFiles.PublishExclusive(_path, new JavaScriptSerializer().Serialize(record)))
                {
                    _lastReason = ReasonAlreadyDispatched;
                    return false;
                }

                return true;
            }
            catch (Exception)
            {
                _lastReason = ReasonClaimWriteFailed;
                return false;
            }
        }
    }
}

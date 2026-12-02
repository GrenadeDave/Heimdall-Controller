using System;
using System.Collections.Generic;
using System.Globalization;
using System.Security.Cryptography;
using System.Text;

namespace Heimdall.Native.Destination
{
    /// <summary>
    /// The proposal in heimdall.transfer-command.v1 form: hex-string IDs and
    /// decimal-string counters, never a 128-bit JSON number.
    /// </summary>
    public sealed class WireProposal
    {
        public string Cluster;
        public string LogicalGrid;
        public string Origin;
        public string Sequence;
        public string Attempt;
        public string SourceNode;
        public string SourceWorld;
        public string SourceSession;
        public string SourceLocalEntity;
        public string DestinationNode;
        public string DestinationWorld;
        public string DestinationSession;
        public string ExpectedEpoch;

        /// <summary>The canonical attempt key, as the activation grant reports it.</summary>
        public string AttemptKey
        {
            get
            {
                return ActivationGrant.AttemptSchema + ":" + Cluster + ":" + Origin + ":" + Sequence + ":" + Attempt;
            }
        }

        public Dictionary<string, object> ToWire()
        {
            return new Dictionary<string, object>
            {
                { "cluster", Cluster },
                { "logicalGrid", LogicalGrid },
                { "origin", Origin },
                { "sequence", Sequence },
                { "attempt", Attempt },
                { "source", TransferWire.Session(SourceNode, SourceWorld, SourceSession) },
                { "sourceLocalEntity", SourceLocalEntity },
                { "destination", TransferWire.Session(DestinationNode, DestinationWorld, DestinationSession) },
                { "expectedEpoch", ExpectedEpoch }
            };
        }
    }

    /// <summary>
    /// Builders for heimdall.transfer-command.v1 requests, checked against
    /// verification/fixtures/transfer-command.fixture.json. No engine references.
    /// </summary>
    public static class TransferWire
    {
        public const string CommandSchema = "heimdall.transfer-command.v1";
        public const string RequestIdDomain = "heimdall.request-id.v1";

        public const string ReasonGrantIdentity = "grant-identity-malformed";
        public const string OfferSchema = "heimdall.transfer-offer.v1";

        /// <summary>The structure scheme every channel transfer uses (Heimdall.Native.Shared v1).</summary>
        public const string ChannelStructureScheme = "heimdall.grid.structure/1";

        /// <summary>Strict lowercase/uppercase hex to bytes; null if malformed or over the cap.</summary>
        public static byte[] FromHex(string hex, long maxBytes)
        {
            if (string.IsNullOrEmpty(hex) || hex.Length % 2 != 0 || hex.Length / 2 > maxBytes)
            {
                return null;
            }

            var bytes = new byte[hex.Length / 2];
            for (var index = 0; index < bytes.Length; index++)
            {
                var high = Nibble(hex[2 * index]);
                var low = Nibble(hex[2 * index + 1]);
                if (high < 0 || low < 0)
                {
                    return null;
                }

                bytes[index] = (byte)((high << 4) | low);
            }

            return bytes;
        }

        private static int Nibble(char c)
        {
            if (c >= '0' && c <= '9') return c - '0';
            if (c >= 'a' && c <= 'f') return c - 'a' + 10;
            if (c >= 'A' && c <= 'F') return c - 'A' + 10;
            return -1;
        }

        public static Dictionary<string, object> Session(string node, string world, string session)
        {
            return new Dictionary<string, object>
            {
                { "node", node },
                { "world", world },
                { "session", session }
            };
        }

        public static Dictionary<string, object> Replica(string node, string world, string session, string localEntity)
        {
            return new Dictionary<string, object>
            {
                { "node", node },
                { "world", world },
                { "session", session },
                { "localEntity", localEntity }
            };
        }

        public static Dictionary<string, object> Request(string requestId, long expectedRevision, string kind, Dictionary<string, object> body)
        {
            return new Dictionary<string, object>
            {
                { "schema", CommandSchema },
                { "requestId", requestId },
                { "expectedRevision", expectedRevision },
                { "command", new Dictionary<string, object> { { kind, body } } }
            };
        }

        public static Dictionary<string, object> ProposalOnly(WireProposal proposal)
        {
            return new Dictionary<string, object> { { "proposal", proposal.ToWire() } };
        }

        public static Dictionary<string, object> Register(string node, string epoch)
        {
            return new Dictionary<string, object>
            {
                { "owner", new Dictionary<string, object> { { "node", node }, { "epoch", epoch } } }
            };
        }

        public static Dictionary<string, object> Stage(WireProposal proposal, string payloadSha256, string structuralSha256, string payloadHex)
        {
            return new Dictionary<string, object>
            {
                { "proposal", proposal.ToWire() },
                {
                    "staged", new Dictionary<string, object>
                    {
                        { "payloadSha256", payloadSha256 },
                        { "structuralSha256", structuralSha256 }
                    }
                },
                { "payloadHex", payloadHex }
            };
        }

        public static Dictionary<string, object> Hold(WireProposal proposal, string reason)
        {
            return new Dictionary<string, object>
            {
                { "proposal", proposal.ToWire() },
                { "reason", reason }
            };
        }

        public static Dictionary<string, object> Acknowledge(
            WireProposal proposal,
            Dictionary<string, object> replica,
            string saveGeneration,
            string payloadSha256,
            string structuralSha256)
        {
            return new Dictionary<string, object>
            {
                { "proposal", proposal.ToWire() },
                {
                    "receipt", new Dictionary<string, object>
                    {
                        { "replica", replica },
                        { "saveGeneration", saveGeneration },
                        { "payloadSha256", payloadSha256 },
                        { "structuralSha256", structuralSha256 }
                    }
                }
            };
        }

        public static Dictionary<string, object> Retire(
            WireProposal proposal,
            Dictionary<string, object> removed,
            string saveGeneration,
            string checkpointSha256)
        {
            return new Dictionary<string, object>
            {
                { "proposal", proposal.ToWire() },
                {
                    "receipt", new Dictionary<string, object>
                    {
                        { "removed", removed },
                        { "saveGeneration", saveGeneration },
                        { "checkpointSha256", checkpointSha256 }
                    }
                }
            };
        }

        /// <summary>
        /// The idempotency key for one logical action. The same action (same
        /// kind, attempt, destination session and evidence) always maps to the
        /// same key, so a retry after a lost reply replays instead of
        /// re-applying, including after a process restart.
        /// </summary>
        public static string RequestId(string kind, params string[] parts)
        {
            var text = new StringBuilder(RequestIdDomain).Append('|').Append(kind);
            foreach (var part in parts)
            {
                text.Append('|').Append(part ?? string.Empty);
            }

            byte[] digest;
            using (var sha = SHA256.Create())
            {
                digest = sha.ComputeHash(new UTF8Encoding(false).GetBytes(text.ToString()));
            }

            var hex = new StringBuilder(32);
            for (var index = 0; index < 16; index++)
            {
                hex.Append(digest[index].ToString("x2", CultureInfo.InvariantCulture));
            }

            var id = hex.ToString();
            // A zero ID is invalid on the wire; the chance is 2^-128, but be exact.
            return id == new string('0', 32) ? "00000000000000000000000000000001" : id;
        }

        /// <summary>
        /// Rebuild the committed proposal from an activation grant projection.
        /// The grant reports identity fields even when it refuses, so this works
        /// at DestinationGranted (before `activate`) as well as after. The
        /// expected epoch is the grant's owner epoch minus one, because the grant
        /// advanced it exactly once.
        /// </summary>
        public static WireProposal ProposalFromGrant(ActivationGrant grant, out string reason)
        {
            reason = ReasonGrantIdentity;
            if (grant == null)
            {
                return null;
            }

            var parts = (grant.AttemptKey ?? string.Empty).Split(':');
            if (parts.Length != 5 || parts[0] != ActivationGrant.AttemptSchema)
            {
                return null;
            }

            ulong ownerEpoch;
            if (!IsDecimal(grant.OwnerEpoch) ||
                !ulong.TryParse(grant.OwnerEpoch, NumberStyles.None, CultureInfo.InvariantCulture, out ownerEpoch) ||
                ownerEpoch == 0)
            {
                return null;
            }

            var proposal = new WireProposal
            {
                Cluster = parts[1],
                Origin = parts[2],
                Sequence = parts[3],
                Attempt = parts[4],
                LogicalGrid = grant.LogicalGridId,
                SourceNode = grant.SourceNode,
                SourceWorld = grant.SourceWorld,
                SourceSession = grant.SourceSession,
                SourceLocalEntity = grant.SourceLocalEntity,
                DestinationNode = grant.DestinationNode,
                DestinationWorld = grant.DestinationWorld,
                DestinationSession = grant.DestinationSession,
                ExpectedEpoch = (ownerEpoch - 1).ToString(CultureInfo.InvariantCulture)
            };
            var valid = IsHexId(proposal.Cluster) && string.Equals(proposal.Cluster, grant.ClusterId, StringComparison.OrdinalIgnoreCase) &&
                        IsNode(proposal.Origin) && IsDecimal(proposal.Sequence) && IsHexId(proposal.Attempt) &&
                        IsHexId(proposal.LogicalGrid) && IsNode(proposal.SourceNode) &&
                        IsHexId(proposal.SourceWorld) && IsHexId(proposal.SourceSession) &&
                        IsSigned(proposal.SourceLocalEntity) && IsNode(proposal.DestinationNode) &&
                        IsHexId(proposal.DestinationWorld) && IsHexId(proposal.DestinationSession);
            if (!valid)
            {
                return null;
            }

            reason = null;
            return proposal;
        }

        /// <summary>
        /// Parse a proposal in wire form (as carried by a v2 envelope or a source
        /// fence record). Every field is checked with the same strict rules the
        /// Controller applies; anything else returns null.
        /// </summary>
        public static WireProposal ProposalFromWire(Dictionary<string, object> wire)
        {
            if (wire == null)
            {
                return null;
            }

            var source = wire.ContainsKey("source") ? wire["source"] as Dictionary<string, object> : null;
            var destination = wire.ContainsKey("destination") ? wire["destination"] as Dictionary<string, object> : null;
            if (source == null || destination == null)
            {
                return null;
            }

            var proposal = new WireProposal
            {
                Cluster = Text(wire, "cluster"),
                LogicalGrid = Text(wire, "logicalGrid"),
                Origin = Text(wire, "origin"),
                Sequence = Text(wire, "sequence"),
                Attempt = Text(wire, "attempt"),
                SourceNode = Text(source, "node"),
                SourceWorld = Text(source, "world"),
                SourceSession = Text(source, "session"),
                SourceLocalEntity = Text(wire, "sourceLocalEntity"),
                DestinationNode = Text(destination, "node"),
                DestinationWorld = Text(destination, "world"),
                DestinationSession = Text(destination, "session"),
                ExpectedEpoch = Text(wire, "expectedEpoch")
            };
            return IsValid(proposal) ? proposal : null;
        }

        public static bool IsValid(WireProposal proposal)
        {
            return proposal != null &&
                   IsHexId(proposal.Cluster) && IsHexId(proposal.LogicalGrid) && IsNode(proposal.Origin) &&
                   IsDecimal(proposal.Sequence) && proposal.Sequence != "0" && IsHexId(proposal.Attempt) &&
                   IsNode(proposal.SourceNode) && IsHexId(proposal.SourceWorld) && IsHexId(proposal.SourceSession) &&
                   IsSigned(proposal.SourceLocalEntity) && proposal.SourceLocalEntity != "0" &&
                   IsNode(proposal.DestinationNode) && IsHexId(proposal.DestinationWorld) &&
                   IsHexId(proposal.DestinationSession) && IsDecimal(proposal.ExpectedEpoch);
        }

        private static string Text(Dictionary<string, object> data, string key)
        {
            object value;
            return data.TryGetValue(key, out value) && value is string ? (string)value : null;
        }

        public static bool IsHex(string value, int length)
        {
            return ActivationGrantValidator.IsHex(value, length);
        }

        /// <summary>32 hex digits, not all zero.</summary>
        public static bool IsHexId(string value)
        {
            return IsHex(value, 32) && value.Trim('0').Length > 0;
        }

        /// <summary>Canonical node ID: lowercase [a-z0-9_-]{1,64}.</summary>
        public static bool IsNode(string value)
        {
            if (string.IsNullOrEmpty(value) || value.Length > 64)
            {
                return false;
            }

            foreach (var c in value)
            {
                if (!((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '-' || c == '_'))
                {
                    return false;
                }
            }

            return true;
        }

        public static bool IsDecimal(string value)
        {
            if (string.IsNullOrEmpty(value) || value.Length > 20)
            {
                return false;
            }

            foreach (var c in value)
            {
                if (c < '0' || c > '9')
                {
                    return false;
                }
            }

            return true;
        }

        public static bool IsSigned(string value)
        {
            return !string.IsNullOrEmpty(value) &&
                   IsDecimal(value[0] == '-' ? value.Substring(1) : value);
        }

        public static string Hex(byte[] bytes)
        {
            var hex = new StringBuilder(bytes.Length * 2);
            foreach (var value in bytes)
            {
                hex.Append(value.ToString("x2", CultureInfo.InvariantCulture));
            }

            return hex.ToString();
        }
    }
}

using System;
using System.Collections.Generic;
using System.Globalization;

namespace Heimdall.Native.Fence
{
    /// <summary>
    /// The fields a supervisor-held grant receipt can carry. Parsing lives here,
    /// rather than in the plugin, so the file-boundary verifier exercises the
    /// same shape the live experiment reads.
    /// </summary>
    public sealed class FenceGrantReceipt
    {
        public string Schema;
        public string Session;
        public string Generation;
        public long GridId;
        public int ThreadId;
        public string Holder;

        public static FenceGrantReceipt FromDictionary(IDictionary<string, object> data)
        {
            if (data == null)
            {
                return null;
            }

            long gridId;
            long.TryParse(Field(data, "grid"), NumberStyles.Integer, CultureInfo.InvariantCulture, out gridId);
            int threadId;
            int.TryParse(Field(data, "thread"), NumberStyles.Integer, CultureInfo.InvariantCulture, out threadId);

            return new FenceGrantReceipt
            {
                Schema = Field(data, "schema"),
                Session = Field(data, "session"),
                Generation = Field(data, "generation"),
                GridId = gridId,
                ThreadId = threadId,
                Holder = Field(data, "holder")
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
    /// Why a receipt was accepted or refused, plus the terms that matched. A
    /// session or generation mismatch is probeable so the live gate counters can
    /// prove which term refused it; absent, malformed and wrong-grid receipts
    /// are rejected before any grant is opened.
    /// </summary>
    public sealed class FenceGrantValidationResult
    {
        public bool Allowed;
        public string Reason;
        public bool SameSession;
        public bool SameGeneration;
        public bool ProbeGate;
    }

    public static class FenceGrantValidation
    {
        public const string ReasonSession = "session";
        public const string ReasonGenerationMissing = "generation-missing";
        public const string ReasonGenerationMalformed = "generation-malformed";
        public const string ReasonGeneration = "generation";
        public const string ReasonGrid = "grid";
        public const string ReasonReceiptMissing = "receipt-missing";

        /// <summary>
        /// The receipt must name the live world session and boot generation. If
        /// the supervisor declared a target grid, the receipt must name that
        /// same grid; otherwise the legacy receipt-selected target is retained.
        /// </summary>
        public static FenceGrantValidationResult Validate(
            FenceGrantReceipt receipt,
            string currentSession,
            string currentGeneration,
            long expectedGridId)
        {
            var result = new FenceGrantValidationResult();
            if (receipt == null)
            {
                result.Reason = ReasonReceiptMissing;
                return result;
            }

            result.SameSession = string.Equals(receipt.Session, currentSession, StringComparison.Ordinal);
            result.SameGeneration = string.Equals(receipt.Generation, currentGeneration, StringComparison.Ordinal);

            if (!result.SameSession)
            {
                result.Reason = ReasonSession;
                result.ProbeGate = true;
                return result;
            }

            if (string.IsNullOrEmpty(receipt.Generation))
            {
                result.Reason = ReasonGenerationMissing;
                return result;
            }

            if (!IsWellFormedGeneration(receipt.Generation))
            {
                result.Reason = ReasonGenerationMalformed;
                return result;
            }

            if (!result.SameGeneration)
            {
                result.Reason = ReasonGeneration;
                result.ProbeGate = true;
                return result;
            }

            if (expectedGridId > 0 && receipt.GridId != expectedGridId)
            {
                result.Reason = ReasonGrid;
                return result;
            }

            result.Allowed = true;
            result.Reason = string.Empty;
            return result;
        }

        public static bool IsWellFormedGeneration(string value)
        {
            Guid parsed;
            return !string.IsNullOrEmpty(value) && Guid.TryParseExact(value, "N", out parsed);
        }
    }
}

using System;

namespace Heimdall.Native.Shared
{
    /// <summary>
    /// A per-frame game-thread time budget shared by every Heimdall spawner in the
    /// process (Backup restores, Destination transfer spawns), so one large restore or
    /// transfer cannot stall a full server, and two at once cannot add up to a stall.
    ///
    /// Model: a token bucket in milliseconds.
    ///   - Each new frame refills <c>BudgetMsPerFrame</c> tokens, up to a full bucket of
    ///     <c>BudgetMsPerFrame</c>.
    ///   - A unit of spawn work with estimate e is admitted when the bucket holds at least
    ///     min(e, BudgetMsPerFrame). So a unit larger than one frame's budget (one big
    ///     grid add, which the engine cannot split) only runs on a frame where no other
    ///     spawn work has run.
    ///   - After the unit runs, its <b>actual</b> cost is charged. The bucket may go
    ///     negative: that debt is repaid by the following frames, so the long-run average
    ///     spawn work never exceeds BudgetMsPerFrame per frame, whoever spends it.
    ///   - A unit waiting longer than <c>MaxDeferFrames</c> is admitted anyway
    ///     (starvation guard), and the admission says so.
    ///
    /// The ledger lives in an AppDomain data slot holding only BCL types (a double[]),
    /// because each plugin may load its own copy of this assembly: statics would not be
    /// shared, the slot is. All calls come from the game thread; the lock only guards
    /// against a plugin calling from elsewhere by mistake.
    ///
    /// Engine-free: the caller passes the frame number and measures the cost.
    /// </summary>
    public sealed class SpawnBudget
    {
        public const string SlotKey = "heimdall.spawn-budget.v1";
        public const double DefaultBudgetMsPerFrame = 8.0;
        public const int DefaultMaxDeferFrames = 600;

        // Ledger layout: [0] frame of the last refill, [1] tokens (ms, may be negative),
        // [2] budget ms per frame, [3] units admitted, [4] units forced by the guard,
        // [5] total ms charged.
        private const int LedgerLength = 6;

        private readonly double[] _ledger;

        public readonly int MaxDeferFrames;

        private SpawnBudget(double[] ledger, int maxDeferFrames)
        {
            _ledger = ledger;
            MaxDeferFrames = maxDeferFrames;
        }

        /// <summary>
        /// The process-wide budget. The first caller's budget wins; later callers that ask
        /// for a different value get the existing ledger (one server, one budget).
        /// </summary>
        public static SpawnBudget Shared(double budgetMsPerFrame, int maxDeferFrames)
        {
            AppDomain domain = AppDomain.CurrentDomain;
            lock (typeof(AppDomain))
            {
                var ledger = domain.GetData(SlotKey) as double[];
                if (ledger == null || ledger.Length != LedgerLength)
                {
                    ledger = NewLedger(budgetMsPerFrame);
                    domain.SetData(SlotKey, ledger);
                }

                return new SpawnBudget(ledger, maxDeferFrames);
            }
        }

        /// <summary>A private ledger, for tests and for callers that must not share.</summary>
        public static SpawnBudget Private(double budgetMsPerFrame, int maxDeferFrames)
        {
            return new SpawnBudget(NewLedger(budgetMsPerFrame), maxDeferFrames);
        }

        private static double[] NewLedger(double budgetMsPerFrame)
        {
            if (!(budgetMsPerFrame > 0) || double.IsInfinity(budgetMsPerFrame)) throw new ArgumentOutOfRangeException("budgetMsPerFrame");
            return new[] { double.NaN, budgetMsPerFrame, budgetMsPerFrame, 0, 0, 0 };
        }

        public double BudgetMsPerFrame
        {
            get { lock (_ledger) return _ledger[2]; }
        }

        public double Tokens(long frame)
        {
            lock (_ledger)
            {
                Refill(frame);
                return _ledger[1];
            }
        }

        public sealed class Admission
        {
            public bool Admitted;

            /// <summary>"fits", "oversized-full-bucket", "starvation-guard", or why not: "wait".</summary>
            public string Reason;

            public double TokensBefore;
        }

        /// <summary>
        /// Asks to run a unit estimated at <paramref name="estimateMs"/> on this frame.
        /// <paramref name="waitedFrames"/> is how long this unit has already been refused.
        /// </summary>
        public Admission TryAdmit(long frame, double estimateMs, int waitedFrames)
        {
            if (estimateMs < 0 || double.IsNaN(estimateMs)) estimateMs = 0;
            lock (_ledger)
            {
                Refill(frame);
                double tokens = _ledger[1];
                double budget = _ledger[2];
                var admission = new Admission { TokensBefore = tokens };
                if (tokens >= Math.Min(estimateMs, budget) && tokens > 0)
                {
                    admission.Admitted = true;
                    admission.Reason = estimateMs > budget ? "oversized-full-bucket" : "fits";
                }
                else if (waitedFrames >= MaxDeferFrames)
                {
                    admission.Admitted = true;
                    admission.Reason = "starvation-guard";
                    _ledger[4]++;
                }
                else
                {
                    admission.Reason = "wait";
                    return admission;
                }

                _ledger[3]++;
                return admission;
            }
        }

        /// <summary>Charges the measured cost of work that ran on <paramref name="frame"/>.</summary>
        public void Charge(long frame, double actualMs)
        {
            if (actualMs < 0 || double.IsNaN(actualMs)) return;
            lock (_ledger)
            {
                Refill(frame);
                _ledger[1] -= actualMs;
                _ledger[5] += actualMs;
            }
        }

        public long UnitsAdmitted
        {
            get { lock (_ledger) return (long)_ledger[3]; }
        }

        public long UnitsForced
        {
            get { lock (_ledger) return (long)_ledger[4]; }
        }

        public double TotalChargedMs
        {
            get { lock (_ledger) return _ledger[5]; }
        }

        private void Refill(long frame)
        {
            double last = _ledger[0];
            if (double.IsNaN(last))
            {
                _ledger[0] = frame;
                return;
            }

            if (frame <= last) return;
            double budget = _ledger[2];
            double refilled = _ledger[1] + (frame - last) * budget;
            _ledger[1] = Math.Min(budget, refilled);
            _ledger[0] = frame;
        }
    }
}

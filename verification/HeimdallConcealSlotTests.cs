using System;
using System.Collections.Generic;
using Heimdall.Native.Commands;

/// <summary>
/// L5-23: the Commands side of heimdall.conceal.v1 (CONCEALMENT.md 5.1, 5.2),
/// driven with fake delegates of the exact types ConcealState.BuildSlot publishes.
/// Registered in HeimdallCommandsTests.cs.
/// </summary>
internal static partial class CommandsTests
{
    private sealed class FakeConceal
    {
        public readonly HashSet<long> Concealed = new HashSet<long>();
        public readonly List<string> Calls = new List<string>();
        public double Distance;
        public long NextToken = 41;

        public IDictionary<string, Delegate> Slot()
        {
            var slot = new Dictionary<string, Delegate>(StringComparer.Ordinal);
            slot["lease"] = new Func<long, string, string, int, bool, long>(delegate(long id, string holder, string reason, int seconds, bool reveal)
            {
                Calls.Add("lease " + id + " " + holder + " " + reason + " " + seconds + " " + (reveal ? "reveal" : "no-reveal"));
                return id <= 0 || seconds < 1 || seconds > 600 ? 0 : ++NextToken;
            });
            slot["renew"] = new Func<long, int, bool>(delegate(long token, int seconds) { Calls.Add("renew " + token); return true; });
            slot["release"] = new Func<long, bool>(delegate(long token) { Calls.Add("release " + token); return true; });
            slot["isConcealed"] = new Func<long, bool>(delegate(long id) { return Concealed.Contains(id); });
            slot["isSettled"] = new Func<long, bool>(delegate(long id) { return !Concealed.Contains(id); });
            slot["revealNear"] = new Func<double, double, double, double, string, int>(delegate(double x, double y, double z, double radius, string reason)
            {
                Calls.Add("revealNear " + x + "," + y + "," + z + " r=" + radius + " " + reason);
                return 2;
            });
            slot["revealDistance"] = new Func<double>(delegate { return Distance; });
            return slot;
        }
    }

    private static void ConcealSlotChecks()
    {
        Check("conceal-slot-name", ConcealSlot.SlotName == "heimdall.conceal.v1");
        Check("conceal-null-slot-skips", ConcealSlot.From(null) == null);
        // Nothing in this test process published the slot: Current() is null, so every call site skips.
        Check("conceal-absent-in-process", ConcealSlot.Current() == null);

        var fake = new FakeConceal();
        fake.Concealed.Add(7);
        var slot = ConcealSlot.From(fake.Slot());
        Check("conceal-is-concealed", slot.IsConcealed(7) && !slot.IsConcealed(8));

        var token = slot.Lease(7, "grids-delete", ConcealSlot.DeleteLeaseSeconds(Extensions.DeadlineSeconds));
        Check("conceal-delete-lease-no-reveal", token == 42 && fake.Calls.Count == 1 &&
            fake.Calls[0] == "lease 7 commands grids-delete " + (Extensions.DeadlineSeconds + 60) + " no-reveal", string.Join(" | ", fake.Calls.ToArray()));
        Check("conceal-delete-lease-covers-deadline", ConcealSlot.DeleteLeaseSeconds(Extensions.DeadlineSeconds) >= Extensions.DeadlineSeconds &&
            ConcealSlot.DeleteLeaseSeconds(10000) == 600 && ConcealSlot.DeleteLeaseSeconds(-500) == 1);
        Check("conceal-lease-refused-is-zero", slot.Lease(0, "grids-delete", 360) == 0);
        Check("conceal-release", slot.Release(token) && fake.Calls[fake.Calls.Count - 1] == "release 42");
        var before = fake.Calls.Count;
        Check("conceal-release-zero-skips", !slot.Release(0) && fake.Calls.Count == before);

        fake.Distance = 0;
        var calls = fake.Calls.Count;
        Check("conceal-reveal-distance-unknown-skips", slot.RevealDistance() == 0 && slot.RevealNear(1, 2, 3, "commands-tp") == 0 && fake.Calls.Count == calls);
        fake.Distance = 3500;
        Check("conceal-reveal-distance-published", slot.RevealDistance() == 3500);
        fake.Distance = double.NaN;
        Check("conceal-reveal-distance-nan-skips", slot.RevealDistance() == 0 && slot.RevealNear(1, 2, 3, "commands-tp") == 0 && fake.Calls.Count == calls);
        fake.Distance = 3500;
        var count = slot.RevealNear(1, 2, 3, "commands-tp");
        Check("conceal-tp-reveal-near", count == 2 && fake.Calls[fake.Calls.Count - 1] == "revealNear 1,2,3 r=3500 commands-tp",
            fake.Calls[fake.Calls.Count - 1]);

        // A slot missing keys, or with keys of another delegate type, acts as "not concealed" / "not leased".
        var odd = new Dictionary<string, Delegate>(StringComparer.Ordinal);
        odd["isConcealed"] = new Func<int, bool>(delegate { return true; });
        odd["lease"] = new Func<long, long>(delegate { return 5; });
        var partial = ConcealSlot.From(odd);
        Check("conceal-mistyped-keys-inert", !partial.IsConcealed(7) && partial.Lease(7, "grids-delete", 360) == 0 && !partial.Release(9) &&
            partial.RevealNear(0, 0, 0, "commands-tp") == 0 && partial.RevealDistance() == 0);

        // A delegate that throws despite the contract never escapes.
        var throwing = new Dictionary<string, Delegate>(StringComparer.Ordinal);
        throwing["isConcealed"] = new Func<long, bool>(delegate { throw new InvalidOperationException("boom"); });
        throwing["lease"] = new Func<long, string, string, int, bool, long>(delegate { throw new InvalidOperationException("boom"); });
        throwing["revealDistance"] = new Func<double>(delegate { throw new InvalidOperationException("boom"); });
        var bad = ConcealSlot.From(throwing);
        Check("conceal-throwing-delegates-contained", !bad.IsConcealed(7) && bad.Lease(7, "grids-delete", 360) == 0 && bad.RevealDistance() == 0);
    }
}

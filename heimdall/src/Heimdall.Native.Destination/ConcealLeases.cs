using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;

namespace Heimdall.Native.Destination
{
    /// <summary>
    /// L1-24: the transfer side of concealment (CONCEALMENT.md 5.1 and 5.2).
    /// The concealment plugin publishes six BCL delegates in the AppDomain slot
    /// "heimdall.conceal.v1". There is no compile dependency on it: when the slot
    /// is absent (concealment off or not loaded) every call here is a no-op and the
    /// transfer behaves exactly as before. The slot is looked up again on every
    /// call until it appears, because plugin load order varies.
    ///
    /// Engine free: the caller supplies the slot source, the clock and an
    /// "entity exists" check. Every call that reaches the slot must be made on
    /// the game thread.
    /// </summary>
    internal sealed class ConcealSlot
    {
        public const string Name = "heimdall.conceal.v1";

        public Func<long, string, string, int, bool, long> Lease;
        public Func<long, int, bool> Renew;
        public Func<long, bool> Release;
        public Func<long, bool> IsConcealed;
        public Func<long, bool> IsSettled;
        public Func<double, double, double, double, string, int> RevealNear;

        /// <summary>The slot's delegates, or null with the reason when the data is absent or the wrong shape.</summary>
        public static ConcealSlot From(object data, out string problem)
        {
            problem = null;
            if (data == null)
            {
                problem = "absent";
                return null;
            }

            var map = data as IDictionary<string, Delegate>;
            if (map == null)
            {
                problem = "not-a-delegate-map:" + data.GetType().FullName;
                return null;
            }

            var slot = new ConcealSlot
            {
                Lease = Get<Func<long, string, string, int, bool, long>>(map, "lease"),
                Renew = Get<Func<long, int, bool>>(map, "renew"),
                Release = Get<Func<long, bool>>(map, "release"),
                IsConcealed = Get<Func<long, bool>>(map, "isConcealed"),
                IsSettled = Get<Func<long, bool>>(map, "isSettled"),
                RevealNear = Get<Func<double, double, double, double, string, int>>(map, "revealNear")
            };
            var missing = new List<string>();
            if (slot.Lease == null) missing.Add("lease");
            if (slot.Renew == null) missing.Add("renew");
            if (slot.Release == null) missing.Add("release");
            if (slot.IsConcealed == null) missing.Add("isConcealed");
            if (slot.IsSettled == null) missing.Add("isSettled");
            if (slot.RevealNear == null) missing.Add("revealNear");
            if (missing.Count > 0)
            {
                problem = "missing-or-mistyped:" + string.Join(",", missing.ToArray());
                return null;
            }

            return slot;
        }

        /// <summary>The live AppDomain slot.</summary>
        public static object FromAppDomain()
        {
            try
            {
                return AppDomain.CurrentDomain.GetData(Name);
            }
            catch (Exception)
            {
                return null;
            }
        }

        private static T Get<T>(IDictionary<string, Delegate> map, string key) where T : class
        {
            Delegate value;
            return map.TryGetValue(key, out value) ? value as T : null;
        }
    }

    internal enum ConcealHold
    {
        /// <summary>No concealment slot: nothing to hold, proceed as before L1-24.</summary>
        Absent,
        Leased,
        /// <summary>The slot returned 0: not leased (unknown entity, or the reveal failed).</summary>
        Refused
    }

    /// <summary>
    /// The leases one plugin (holder) keeps. A "want" is an entity that must not
    /// conceal for a reason; `Pump` takes, renews and releases the actual leases.
    /// Wants are open-ended (until `Unwant` or `Track` drops them) or end at a
    /// time. A lease lasts `LeaseSeconds` and is renewed well before it expires,
    /// so a crashed holder's leases lapse by themselves.
    /// </summary>
    internal sealed class ConcealLeases
    {
        public const int LeaseSeconds = 120;
        public const long RenewEveryMs = 30000;
        public const long PumpEveryMs = 1000;

        private sealed class Want
        {
            public long Id;
            public string Reason;
            public bool Reveal;
            public long UntilMs;   // 0: until dropped
            public long Token;
            public long RenewedMs;
            public bool Refused;
        }

        private readonly string _holder;
        private readonly Func<object> _source;
        private readonly Action<string, string[]> _write;
        private readonly Func<long> _now;
        private readonly Dictionary<long, Want> _wants = new Dictionary<long, Want>();
        private ConcealSlot _slot;
        private string _lastProblem;
        private long _lastPumpMs = long.MinValue;
        private long _lastWatchMs = long.MinValue;
        private long _lastBeatMs = long.MinValue;
        private readonly Dictionary<long, string> _watched = new Dictionary<long, string>();

        public ConcealLeases(string holder, Func<object> source, Action<string, string[]> write, Func<long> nowMs)
        {
            _holder = holder;
            _source = source ?? ConcealSlot.FromAppDomain;
            _write = write ?? delegate { };
            _now = nowMs ?? MonotonicMs;
        }

        public static long MonotonicMs()
        {
            return Stopwatch.GetTimestamp() / (Stopwatch.Frequency / 1000);
        }

        /// <summary>True when the concealment slot is loaded. Looked up again until it is.</summary>
        public bool Present
        {
            get { return Slot() != null; }
        }

        public int Count
        {
            get { return _wants.Count; }
        }

        public bool Wants(long id)
        {
            return _wants.ContainsKey(id);
        }

        /// <summary>The lease token held for the entity, or 0.</summary>
        public long TokenOf(long id)
        {
            Want want;
            return _wants.TryGetValue(id, out want) ? want.Token : 0;
        }

        /// <summary>
        /// Game thread. Keep `id` from concealing for `reason`, taking the lease now
        /// (with `reveal`, the group is revealed before this returns). A refused
        /// lease stays wanted and is retried by `Pump`.
        /// </summary>
        public ConcealHold Hold(long id, string reason, bool reveal, long untilMs)
        {
            Want want;
            if (!_wants.TryGetValue(id, out want))
            {
                want = new Want { Id = id, Reason = reason, UntilMs = untilMs };
                _wants[id] = want;
            }
            else if (untilMs == 0 || want.UntilMs != 0)
            {
                // Open-ended wins over timed; two timed wants keep the later end.
                // An open-ended want is never shortened by a timed one.
                want.Reason = reason;
                want.UntilMs = untilMs == 0 ? 0 : Math.Max(untilMs, want.UntilMs);
            }

            want.Reveal = want.Reveal || reveal;

            var slot = Slot();
            if (slot == null)
            {
                return ConcealHold.Absent;
            }

            if (want.Token != 0)
            {
                if (reveal && slot.IsConcealed(id))
                {
                    // Held but somehow concealed (a lease that lapsed): take a fresh one.
                    want.Token = 0;
                }
                else
                {
                    return ConcealHold.Leased;
                }
            }

            return Take(slot, want) ? ConcealHold.Leased : ConcealHold.Refused;
        }

        /// <summary>Stop wanting `id` and release its lease.</summary>
        public void Unwant(long id, string why)
        {
            Want want;
            if (!_wants.TryGetValue(id, out want))
            {
                return;
            }

            _wants.Remove(id);
            Drop(want, why);
        }

        /// <summary>
        /// Reconcile the open-ended wants for `reason` with `ids`: new ids are
        /// held (with reveal), ids no longer listed are released. Other reasons
        /// and timed wants are untouched. `exists` skips entities not in the world.
        /// </summary>
        public void Track(string reason, ICollection<long> ids, Func<long, bool> exists)
        {
            var drop = new List<long>();
            foreach (var pair in _wants)
            {
                if (pair.Value.Reason == reason && pair.Value.UntilMs == 0 && !ids.Contains(pair.Key))
                {
                    drop.Add(pair.Key);
                }
            }

            foreach (var id in drop)
            {
                Unwant(id, "untracked");
            }

            foreach (var id in ids)
            {
                Want existing;
                if (_wants.TryGetValue(id, out existing) && existing.UntilMs == 0 && existing.Reason == reason &&
                    (existing.Token != 0 || existing.Refused))
                {
                    // Held, or refused and left to Pump's retry.
                    continue;
                }

                if (exists != null && !exists(id))
                {
                    continue;
                }

                // New, or a timed want for the same grid (a transfer in progress)
                // that the fence now owns open-ended.
                Hold(id, reason, true, 0);
            }
        }

        /// <summary>
        /// True when every id is settled (revealed and two update-100 cycles run),
        /// or when concealment is absent. Never concealed counts as settled.
        /// </summary>
        public bool Settled(IEnumerable<long> ids)
        {
            var slot = Slot();
            if (slot == null)
            {
                return true;
            }

            foreach (var id in ids)
            {
                if (!slot.IsSettled(id))
                {
                    return false;
                }
            }

            return true;
        }

        /// <summary>Instant arrival: reveal concealed groups near a point. 0 when absent.</summary>
        public int RevealNear(double x, double y, double z, double radius, string reason)
        {
            var slot = Slot();
            if (slot == null)
            {
                return 0;
            }

            // Logged every time (once per arrival or restore), so a lab run sees
            // the reveal ran even when nothing near was concealed.
            var count = slot.RevealNear(x, y, z, radius, reason);
            _write("conceal-reveal-near", new[] { "holder", _holder, "reason", reason, "revealed", Number(count),
                "at", Coordinate(x) + "," + Coordinate(y) + "," + Coordinate(z), "radius", Coordinate(radius) });
            return count;
        }

        /// <summary>
        /// Game thread, every frame (it does work at most once a second unless
        /// `force`): expire timed wants, retry refused or missing leases, renew
        /// leases close to expiry, re-take a lease the slot says has ended.
        /// </summary>
        public void Pump(Func<long, bool> exists, bool force)
        {
            var now = _now();
            if (!force && _lastPumpMs != long.MinValue && now - _lastPumpMs < PumpEveryMs)
            {
                return;
            }

            _lastPumpMs = now;
            var expired = new List<long>();
            foreach (var pair in _wants)
            {
                if (pair.Value.UntilMs != 0 && now >= pair.Value.UntilMs)
                {
                    expired.Add(pair.Key);
                }
            }

            foreach (var id in expired)
            {
                Unwant(id, "expired");
            }

            var slot = Slot();
            if (slot == null)
            {
                return;
            }

            foreach (var want in new List<Want>(_wants.Values))
            {
                if (exists != null && !exists(want.Id))
                {
                    // The grid left the world (retired, removed): its lease ended with it.
                    _wants.Remove(want.Id);
                    if (want.Token != 0)
                    {
                        _write("conceal-lease-ended", new[] { "holder", _holder, "id", Number(want.Id), "reason", want.Reason, "why", "entity-gone" });
                    }

                    continue;
                }

                if (want.Token == 0)
                {
                    Take(slot, want);
                    continue;
                }

                if (now - want.RenewedMs >= RenewEveryMs)
                {
                    if (slot.Renew(want.Token, LeaseSeconds))
                    {
                        want.RenewedMs = now;
                    }
                    else
                    {
                        _write("conceal-lease-lapsed", new[] { "holder", _holder, "id", Number(want.Id), "token", Number(want.Token), "reason", want.Reason });
                        want.Token = 0;
                        want.Reveal = true;
                        Take(slot, want);
                    }
                }
            }
        }

        /// <summary>
        /// Lab evidence (CONCEALMENT.md 9.3 item 4): samples `isConcealed` and
        /// `isSettled` for `ids` at most once a second and writes `conceal-watch`
        /// when an id's state changes, and for every id each `beatMs`. A grid not in
        /// the world (`exists` false) reads "gone". Read only: never leases. Callers
        /// pass ids only in a lab build (HEIMDALL_LAB_CONCEAL_WATCH).
        /// </summary>
        public void Watch(IEnumerable<long> ids, Func<long, bool> exists, long beatMs)
        {
            if (ids == null)
            {
                return;
            }

            var now = _now();
            if (_lastWatchMs != long.MinValue && now - _lastWatchMs < PumpEveryMs)
            {
                return;
            }

            _lastWatchMs = now;
            var slot = Slot();
            if (slot == null)
            {
                return;
            }

            var beat = _lastBeatMs == long.MinValue || now - _lastBeatMs >= beatMs;
            if (beat)
            {
                _lastBeatMs = now;
            }

            foreach (var id in ids)
            {
                var gone = exists != null && !exists(id);
                var concealed = !gone && slot.IsConcealed(id);
                var settled = !gone && slot.IsSettled(id);
                var state = gone ? "gone" : concealed ? "concealed" : settled ? "settled" : "revealed";
                string last;
                var changed = !_watched.TryGetValue(id, out last) || last != state;
                _watched[id] = state;
                if (changed || beat)
                {
                    _write("conceal-watch", new[] { "holder", _holder, "id", Number(id), "state", state,
                        "concealed", concealed ? "true" : "false", "why", changed ? "change" : "beat", "leased", Wants(id) ? "true" : "false" });
                }
            }
        }

        /// <summary>
        /// Lab: the ids named by HEIMDALL_LAB_CONCEAL_WATCH (comma separated), plus
        /// the words it contains ("fenced", "arrivals"). Empty in a release build.
        /// </summary>
        public static long[] WatchIds(string spec, out HashSet<string> words)
        {
            words = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            var ids = new List<long>();
            foreach (var part in (spec ?? string.Empty).Split(','))
            {
                var text = part.Trim();
                long id;
                if (text.Length == 0)
                {
                    continue;
                }

                if (long.TryParse(text, NumberStyles.Integer, CultureInfo.InvariantCulture, out id) && id != 0)
                {
                    ids.Add(id);
                }
                else
                {
                    words.Add(text);
                }
            }

            return ids.ToArray();
        }

        /// <summary>Release every lease (plugin unload).</summary>
        public void ReleaseAll(string why)
        {
            foreach (var want in new List<Want>(_wants.Values))
            {
                Drop(want, why);
            }

            _wants.Clear();
        }

        private bool Take(ConcealSlot slot, Want want)
        {
            // Evidence (9.3 item 4a): whether the group was concealed when it was leased.
            var wasConcealed = slot.IsConcealed(want.Id);
            var token = slot.Lease(want.Id, _holder, want.Reason, LeaseSeconds, want.Reveal);
            if (token == 0)
            {
                if (!want.Refused)
                {
                    want.Refused = true;
                    _write("conceal-lease-refused", new[] { "holder", _holder, "id", Number(want.Id), "reason", want.Reason, "reveal", want.Reveal ? "true" : "false" });
                }

                return false;
            }

            want.Token = token;
            want.RenewedMs = _now();
            want.Refused = false;
            _write("conceal-lease", new[] { "holder", _holder, "id", Number(want.Id), "token", Number(token), "reason", want.Reason,
                "reveal", want.Reveal ? "true" : "false", "until", want.UntilMs == 0 ? "released" : "timed",
                "wasConcealed", wasConcealed ? "true" : "false" });
            return true;
        }

        private void Drop(Want want, string why)
        {
            if (want.Token == 0)
            {
                return;
            }

            var slot = Slot();
            var released = slot != null && slot.Release(want.Token);
            _write("conceal-release", new[] { "holder", _holder, "id", Number(want.Id), "token", Number(want.Token), "reason", want.Reason,
                "why", why ?? string.Empty, "released", released ? "true" : "false" });
            want.Token = 0;
        }

        private ConcealSlot Slot()
        {
            if (_slot != null)
            {
                return _slot;
            }

            object data;
            try
            {
                data = _source();
            }
            catch (Exception)
            {
                data = null;
            }

            string problem;
            _slot = ConcealSlot.From(data, out problem);
            if (_slot != null)
            {
                _write("conceal-slot", new[] { "holder", _holder, "slot", ConcealSlot.Name, "state", "present", "wants", Number(_wants.Count) });
            }
            else if (problem != "absent" && problem != _lastProblem)
            {
                _lastProblem = problem;
                _write("conceal-slot", new[] { "holder", _holder, "slot", ConcealSlot.Name, "state", "unusable", "problem", problem });
            }

            return _slot;
        }

        private static string Number(long value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }

        private static string Coordinate(double value)
        {
            return value.ToString("0.#", CultureInfo.InvariantCulture);
        }
    }
}

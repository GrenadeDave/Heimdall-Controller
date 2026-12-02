using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Threading;
using Sandbox.Game.Entities.Character;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using VRage.Game;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRage.ObjectBuilders;

namespace Heimdall.Native.Destination
{
    /// <summary>
    /// L1-22, the game side of <see cref="ParkedBook"/>: a player never loses
    /// a parked character to a server restart.
    ///
    /// Run 4 showed the gap: the arrived character was saved, then missing
    /// after the restart. The arrival never linked the character to its
    /// identity (<c>CharacterEntityId 0</c>, no saved characters), the Steam
    /// binding lived only in memory, and the damage protection was an
    /// in-memory set. Keen's trash collector also removes an offline
    /// player's character once <c>PlayerCharacterRemovalThreshold</c> minutes
    /// have passed since the identity's <c>LastLogoutTime</c>.
    ///
    /// The keeper therefore, for every record:
    /// <list type="bullet">
    /// <item>re-applies it from the first game tick, before Keen's cleanup can
    ///   act: rebinds the Steam ID to the recorded identity, links the
    ///   character to that identity (so the save carries it), protects it from
    ///   damage, and keeps the identity's logout time current while the
    ///   character stays parked;</item>
    /// <item>spawns it again from the record if it is gone and the Controller
    ///   says this node owns the row at rest (never mid-transfer, never when the
    ///   Controller can't be read);</item>
    /// <item>releases it when a player controls it, or once it is gone and
    ///   another node owns the row.</item>
    /// </list>
    /// The book file and the Controller are touched only on the keeper's own
    /// thread; the tick does entity work only.
    /// </summary>
    public sealed class ParkedKeeper : IDisposable
    {
        /// <summary>Entities a damage handler keeps alive while nobody controls them.</summary>
        internal static readonly HashSet<long> Protected = new HashSet<long>();

        private static bool _damageHooked;

        /// <summary>The node's keeper (set by the plugin); null when there is no book.</summary>
        internal static ParkedKeeper Current;

        /// <summary>Ticks between checks (about 2 s).</summary>
        private const int CheckEveryTicks = 120;

        /// <summary>The Controller is asked about each record this often (ms).</summary>
        private const int ViewEveryMs = 15000;

        private readonly ParkedBook _book;
        private readonly BridgeClient _client;
        private readonly string _node;
        private readonly Action<string, string[]> _write;
        private readonly object _gate = new object();
        private readonly Dictionary<string, ParkedAuthority> _views = new Dictionary<string, ParkedAuthority>(StringComparer.OrdinalIgnoreCase);
        private readonly Dictionary<string, int> _viewGeneration = new Dictionary<string, int>(StringComparer.OrdinalIgnoreCase);
        private readonly Dictionary<string, int> _restoredAt = new Dictionary<string, int>(StringComparer.OrdinalIgnoreCase);
        private readonly HashSet<string> _reported = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        private readonly Queue<Action> _writes = new Queue<Action>();
        private readonly ManualResetEvent _stop = new ManualResetEvent(false);
        private readonly AutoResetEvent _wake = new AutoResetEvent(false);
        private Thread _thread;
        private long _ticks;
        private bool _firstPass = true;

        public ParkedKeeper(ParkedBook book, BridgeClient client, string node, Action<string, string[]> write)
        {
            _book = book;
            _client = client;
            _node = node ?? string.Empty;
            _write = write;
            // L1-24: a restore is an instant arrival. Parked characters themselves
            // count as near in concealment's own rule (CONCEALMENT.md 5.2), so the
            // grids around a kept character never conceal; this covers the frame
            // a restored one is placed. No-op without the concealment slot.
            _conceal = new ConcealLeases("heimdall.parked", null, write, null);
        }

        private readonly ConcealLeases _conceal;

        public void Start()
        {
            var records = _book.All();
            _write("parked-book", new[]
            {
                "path", _book.FilePath,
                "records", records.Count.ToString(CultureInfo.InvariantCulture),
                "unreadable", _book.Unreadable ? "true" : "false",
                "controller", _client != null ? "true" : "false"
            });
            _thread = new Thread(Loop) { IsBackground = true, Name = "heimdall-parked" };
            _thread.Start();
        }

        /// <summary>
        /// Game thread, after the arrival's fingerprint matched: protect the
        /// character, link it to its identity and record it durably.
        /// </summary>
        public void Record(string logicalId, MyCharacter character, ulong steam, long identity, string name, string digest)
        {
            var builder = character.GetObjectBuilder(false) as MyObjectBuilder_Character;
            var encoded = string.Empty;
            if (builder != null)
            {
                using (var stream = new MemoryStream())
                {
                    if (VRage.ObjectBuilders.Private.MyObjectBuilderSerializerKeen.SerializePB(stream, builder))
                    {
                        encoded = Convert.ToBase64String(stream.ToArray());
                    }
                }
            }

            var record = new ParkedRecord
            {
                LogicalId = logicalId,
                EntityId = character.EntityId,
                Steam = steam,
                Identity = identity,
                Name = name ?? string.Empty,
                Digest = digest ?? string.Empty,
                Builder = encoded,
                ParkedUnixMs = (long)(DateTime.UtcNow - new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalMilliseconds
            };
            Reapply(record, character, false);
            Enqueue(() =>
            {
                _book.Put(record);
                _write("parked-recorded", new[]
                {
                    "logicalId", record.LogicalId, "id", Number(record.EntityId), "identity", Number(record.Identity),
                    "builderBytes", Number(encoded.Length * 3L / 4)
                });
            });
            lock (_gate)
            {
                _reported.Add(logicalId);
            }
        }

        /// <summary>Game thread, every tick from the first one.</summary>
        public void Update()
        {
            _ticks++;
            if (MySession.Static == null || MySession.Static.Players == null || MyAPIGateway.Entities == null)
            {
                return;
            }

            if (!_firstPass && _ticks % CheckEveryTicks != 0)
            {
                return;
            }

            _firstPass = false;
            HookDamage();
            foreach (var record in _book.All())
            {
                try
                {
                    Check(record);
                }
                catch (Exception error)
                {
                    _write("parked-error", new[] { "logicalId", record.LogicalId, "reason", error.GetType().Name + ": " + error.Message });
                }
            }
        }

        private void Check(ParkedRecord record)
        {
            IMyEntity entity;
            MyAPIGateway.Entities.TryGetEntityById(record.EntityId, out entity);
            var character = entity as MyCharacter;
            var present = character != null && !character.MarkedForClose && !character.Closed && !character.IsDead;
            var controlled = present && MyAPIGateway.Players.GetPlayerControllingEntity(character) != null;
            ParkedAuthority view;
            int generation;
            lock (_gate)
            {
                if (!_views.TryGetValue(record.LogicalId, out view))
                {
                    view = ParkedAuthority.Unknown();
                }

                _viewGeneration.TryGetValue(record.LogicalId, out generation);
            }

            var action = ParkedBook.Decide(present, controlled, view, _node);
            switch (action)
            {
                case ParkedAction.Reapply:
                    Reapply(record, character, true);
                    break;
                case ParkedAction.Release:
                    Release(record, controlled ? "player-arrived" : "owner-moved", view);
                    break;
                case ParkedAction.Restore:
                    int last;
                    lock (_gate)
                    {
                        if (_restoredAt.TryGetValue(record.LogicalId, out last) && last == generation)
                        {
                            // One try per Controller answer: a failed restore waits for a fresh view.
                            return;
                        }

                        _restoredAt[record.LogicalId] = generation;
                    }

                    Restore(record, character, view);
                    break;
                default:
                    lock (_gate)
                    {
                        if (!_reported.Add(record.LogicalId + "#wait"))
                        {
                            return;
                        }
                    }

                    _write("parked-waiting", new[]
                    {
                        "logicalId", record.LogicalId, "id", Number(record.EntityId), "present", present ? "true" : "false",
                        "controller", view.Known ? "known" : "unknown", "phase", view.Phase, "owner", view.OwnerNode
                    });
                    break;
            }
        }

        /// <summary>Protect, rebind and link the character; keep its identity off the trash timer.</summary>
        private void Reapply(ParkedRecord record, MyCharacter character, bool fromCheck)
        {
            lock (Protected)
            {
                Protected.Add(character.EntityId);
            }

            string bind;
            var identityId = LabIdentity.Rebind(record.Steam, record.Identity, out bind);
            var identity = identityId == 0 ? null : MySession.Static.Players.TryGetIdentity(identityId);
            var linked = "no-identity";
            if (identity != null)
            {
                if (identity.Character != character)
                {
                    identity.ChangeCharacter(character);
                    linked = "linked";
                }
                else
                {
                    linked = "already";
                }

                // Keen's trash removes an offline player's character once the
                // threshold has passed since this time; a parked character is
                // never abandoned, so the clock is kept current.
                identity.LastLogoutTime = DateTime.Now;
            }

            if (!fromCheck)
            {
                return;
            }

            lock (_gate)
            {
                if (!_reported.Add(record.LogicalId))
                {
                    return;
                }
            }

            _write("parked-reapplied", new[]
            {
                "logicalId", record.LogicalId, "id", Number(character.EntityId), "identity", Number(identityId),
                "bind", bind, "link", linked
            });
        }

        private void Restore(ParkedRecord record, MyCharacter leftover, ParkedAuthority view)
        {
            MyObjectBuilder_Character builder = null;
            ulong size;
            byte[] bytes = null;
            try
            {
                bytes = Convert.FromBase64String(record.Builder ?? string.Empty);
            }
            catch (FormatException)
            {
            }

            if (bytes == null || bytes.Length == 0 || !MyObjectBuilderSerializer.DeserializePB(bytes, out builder, out size) || builder == null)
            {
                _write("parked-restore-refused", new[] { "logicalId", record.LogicalId, "id", Number(record.EntityId), "reason", "builder-unreadable" });
                return;
            }

            if (leftover != null && !leftover.Closed)
            {
                // A dead body (or one being closed) holds the entity ID.
                leftover.Close();
            }

            string bind;
            var identityId = LabIdentity.Rebind(record.Steam, record.Identity, out bind);
            if (identityId == 0)
            {
                _write("parked-restore-refused", new[] { "logicalId", record.LogicalId, "id", Number(record.EntityId), "reason", "identity-bind", "detail", bind });
                return;
            }

            builder.OwningPlayerIdentityId = identityId;
            IMyEntity taken;
            if (MyAPIGateway.Entities.TryGetEntityById(record.EntityId, out taken) && taken != null)
            {
                // The ID went to something else: spawn under a fresh one.
                MyAPIGateway.Entities.RemapObjectBuilder(builder);
            }

            if (builder.PositionAndOrientation.HasValue)
            {
                try
                {
                    var at = builder.PositionAndOrientation.Value.Position;
                    _conceal.RevealNear(at.X, at.Y, at.Z, ArrivalHost.ArrivalRevealMetres, "parked-restore");
                }
                catch (Exception error)
                {
                    _write("conceal-error", new[] { "reason", "parked-restore: " + error.Message });
                }
            }

            HookDamage();
            var entity = MyAPIGateway.Entities.CreateFromObjectBuilderAndAdd(builder);
            var character = entity as MyCharacter;
            if (character == null)
            {
                if (entity != null)
                {
                    entity.Close();
                }

                _write("parked-restore-refused", new[] { "logicalId", record.LogicalId, "id", Number(record.EntityId), "reason", "engine-returned-nothing" });
                return;
            }

            var live = CharacterReader.Fingerprint(
                character.GetObjectBuilder(false) as MyObjectBuilder_Character,
                "steam:" + record.Steam.ToString(CultureInfo.InvariantCulture));
            if (record.Digest.Length > 0 && !string.Equals(live.Digest, record.Digest, StringComparison.OrdinalIgnoreCase))
            {
                character.Close();
                _write("parked-restore-refused", new[]
                {
                    "logicalId", record.LogicalId, "id", Number(record.EntityId), "reason", "structure-hash",
                    "expected", record.Digest, "actual", live.Digest
                });
                return;
            }

            var restored = record;
            if (character.EntityId != record.EntityId)
            {
                restored = new ParkedRecord
                {
                    LogicalId = record.LogicalId, EntityId = character.EntityId, Steam = record.Steam, Identity = identityId,
                    Name = record.Name, Digest = record.Digest, Builder = record.Builder, ParkedUnixMs = record.ParkedUnixMs
                };
                Enqueue(() => _book.Put(restored));
            }

            lock (_gate)
            {
                _reported.Remove(record.LogicalId);
            }

            Reapply(restored, character, true);
            _write("parked-restored", new[]
            {
                "logicalId", record.LogicalId, "id", Number(character.EntityId), "recordedId", Number(record.EntityId),
                "identity", Number(identityId), "phase", view.Phase, "owner", view.OwnerNode, "hash", live.Digest
            });
        }

        private void Release(ParkedRecord record, string why, ParkedAuthority view)
        {
            lock (Protected)
            {
                Protected.Remove(record.EntityId);
            }

            Enqueue(() =>
            {
                if (_book.Remove(record.LogicalId))
                {
                    _write("parked-released", new[]
                    {
                        "logicalId", record.LogicalId, "id", Number(record.EntityId), "reason", why,
                        "phase", view.Phase, "owner", view.OwnerNode
                    });
                }
            });
        }

        /// <summary>A protected character takes no damage while nobody controls it (registered once per process).</summary>
        internal static void HookDamage()
        {
            if (_damageHooked || MyAPIGateway.Session == null || MyAPIGateway.Session.DamageSystem == null)
            {
                return;
            }

            _damageHooked = true;
            MyAPIGateway.Session.DamageSystem.RegisterBeforeDamageHandler(0, (object target, ref MyDamageInformation info) =>
            {
                var hit = target as IMyEntity;
                if (hit == null)
                {
                    return;
                }

                bool parked;
                lock (Protected)
                {
                    parked = Protected.Contains(hit.EntityId);
                }

                if (parked && MyAPIGateway.Players.GetPlayerControllingEntity(hit) == null)
                {
                    info.Amount = 0;
                }
            });
        }

        private void Enqueue(Action write)
        {
            lock (_writes)
            {
                _writes.Enqueue(write);
            }

            _wake.Set();
        }

        /// <summary>Keeper thread: durable writes first, then the Controller's view of each record.</summary>
        private void Loop()
        {
            var nextView = DateTime.UtcNow;
            var handles = new WaitHandle[] { _stop, _wake };
            while (true)
            {
                while (true)
                {
                    Action write = null;
                    lock (_writes)
                    {
                        if (_writes.Count > 0)
                        {
                            write = _writes.Dequeue();
                        }
                    }

                    if (write == null)
                    {
                        break;
                    }

                    try
                    {
                        write();
                    }
                    catch (Exception error)
                    {
                        _write("parked-error", new[] { "reason", "write: " + error.GetType().Name + ": " + error.Message });
                    }
                }

                if (DateTime.UtcNow >= nextView)
                {
                    nextView = DateTime.UtcNow.AddMilliseconds(ViewEveryMs);
                    foreach (var record in _book.All())
                    {
                        var view = _client == null ? ParkedAuthority.Unknown() : ParkedAuthority.From(_client.Get("/v1/authority/" + record.LogicalId));
                        lock (_gate)
                        {
                            _views[record.LogicalId] = view;
                            int generation;
                            _viewGeneration.TryGetValue(record.LogicalId, out generation);
                            _viewGeneration[record.LogicalId] = generation + 1;
                        }
                    }
                }

                var wait = (int)Math.Max(50, Math.Min(ViewEveryMs, (nextView - DateTime.UtcNow).TotalMilliseconds));
                if (WaitHandle.WaitAny(handles, wait) == 0)
                {
                    return;
                }
            }
        }

        private static string Number(long value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }

        public void Dispose()
        {
            _stop.Set();
            if (_thread != null)
            {
                _thread.Join(5000);
            }

            // A record queued in the last moments is still written.
            while (true)
            {
                Action write = null;
                lock (_writes)
                {
                    if (_writes.Count > 0)
                    {
                        write = _writes.Dequeue();
                    }
                }

                if (write == null)
                {
                    break;
                }

                try
                {
                    write();
                }
                catch (Exception)
                {
                }
            }
        }
    }
}

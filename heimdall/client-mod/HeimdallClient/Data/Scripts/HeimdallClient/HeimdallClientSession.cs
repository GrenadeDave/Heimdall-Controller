using System;
using Sandbox.ModAPI;
using VRage.Game.Components;

namespace HeimdallClient
{
    /// <summary>
    /// The Heimdall client mod. A Heimdall server adds this workshop mod to the
    /// world a joining client downloads; nobody installs it by hand. When the
    /// server sends a move message, the client goes to the menu and joins the
    /// named server through the game's own join path (version and data-hash
    /// checks, password prompt, mod download), exactly like Join Game.
    ///
    /// Server-only checks:
    /// - The handler is registered only on a multiplayer client, never on a
    ///   server or in single player.
    /// - A message is acted on only when it arrived from the server
    ///   (<c>fromServer</c>), never from another client.
    /// - It must decode as a version 1 move message (<see cref="HeimdallMoveMessage"/>).
    ///
    /// It has no other message, no commands and no UI beyond one notification.
    /// </summary>
    [MySessionComponentDescriptor(MyUpdateOrder.AfterSimulation)]
    public class HeimdallClientSession : MySessionComponentBase
    {
        private bool _registered;
        private string _pending;
        private DateTime _dueUtc;

        public override void LoadData()
        {
            var multiplayer = MyAPIGateway.Multiplayer;
            if (multiplayer == null || !multiplayer.MultiplayerActive || multiplayer.IsServer)
            {
                return;
            }

            multiplayer.RegisterSecureMessageHandler(HeimdallMoveMessage.Channel, OnMessage);
            _registered = true;
        }

        protected override void UnloadData()
        {
            if (_registered && MyAPIGateway.Multiplayer != null)
            {
                MyAPIGateway.Multiplayer.UnregisterSecureMessageHandler(HeimdallMoveMessage.Channel, OnMessage);
            }

            _registered = false;
            _pending = null;
        }

        private void OnMessage(ushort channel, byte[] data, ulong sender, bool fromServer)
        {
            if (!fromServer || channel != HeimdallMoveMessage.Channel || _pending != null)
            {
                return;
            }

            string address;
            int delayMs;
            if (!HeimdallMoveMessage.TryDecode(data, out address, out delayMs))
            {
                return;
            }

            _pending = address;
            _dueUtc = DateTime.UtcNow.AddMilliseconds(delayMs);
            MyAPIGateway.Utilities.ShowNotification("Moving you to the next server...", Math.Max(3000, delayMs + 2000), "White");
        }

        public override void UpdateAfterSimulation()
        {
            if (_pending == null || DateTime.UtcNow < _dueUtc)
            {
                return;
            }

            var address = _pending;
            _pending = null;
            // Unloads this session and joins `address` through the normal join
            // path. Returns at once on a dedicated server (never reached here).
            MyAPIGateway.Multiplayer.JoinServer(address);
        }
    }
}

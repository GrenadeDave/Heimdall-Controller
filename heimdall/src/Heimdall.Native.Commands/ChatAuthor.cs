namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L9-01 (CRITICAL): <c>ChatMsg.Author</c> is a field of the client's own
    /// payload. Before this check the player-chat prefix ran commands as that
    /// Steam ID, so a modified client could send "!give ..." as an admin (or as
    /// 0, the console). The author must be the network sender of the event.
    /// Engine-free, so it is tested offline (verification/HeimdallCommandsTests.cs).
    /// </summary>
    public static class ChatAuthor
    {
        /// <summary>
        /// May a message that names <paramref name="author"/> be taken as that
        /// player's? <paramref name="contextValid"/> and
        /// <paramref name="locallyInvoked"/> come from <c>MyEventContext.Current</c>:
        /// outside a network event (a direct call, the lab injection) the context
        /// is not valid and there is no remote sender to check; a server-raised
        /// event is locally invoked. A client's event must name its own sender.
        /// </summary>
        public static bool Accepts(bool contextValid, bool locallyInvoked, ulong sender, ulong author)
        {
            if (!contextValid || locallyInvoked)
            {
                return true;
            }

            return sender != 0 && author == sender;
        }
    }
}

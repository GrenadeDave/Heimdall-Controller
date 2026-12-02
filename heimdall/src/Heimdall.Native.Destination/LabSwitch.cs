using System;

namespace Heimdall.Native.Destination
{
    /// <summary>
    /// L5-07 INFO: the only way the Fence and Destination plugins read a lab
    /// switch (<c>HEIMDALL_LAB_*</c>, <c>HEIMDALL_DEST_FAULT</c>). A release
    /// build (no <c>HEIMDALL_LAB</c> symbol) never reads the environment for
    /// them, so every lab mover, fault and identity shortcut is inert. Build
    /// with <c>-p:HeimdallLab=true</c> (output in <c>bin\Lab</c>) for the live
    /// harnesses. Shared verbatim by Destination and Fence.
    /// </summary>
    public static class LabSwitch
    {
#if HEIMDALL_LAB
        public const bool Compiled = true;

        public static string Get(string name)
        {
            return Environment.GetEnvironmentVariable(name);
        }
#else
        public const bool Compiled = false;

        public static string Get(string name)
        {
            return null;
        }
#endif

        public static bool On(string name)
        {
            return Get(name) == "1";
        }
    }
}

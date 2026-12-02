# Heimdall client mod

This is a workshop mod a Heimdall server adds to the world a joining client downloads. It lets the server move that client to another server in the cluster with no manual install.

- **Mod:** `HeimdallClient/Data/Scripts/HeimdallClient/`. These are mod scripts, compiled by the game's script compiler: C# 6 at most, whitelisted APIs only.
- **Wire format:** `HeimdallMoveMessage.cs` on channel 18514. The server plugin `Heimdall.Native.Redirect` links the same file.
- **Tests:** `verification/HeimdallClientModWireTests.cs` has 28 cases. They check golden bytes, that the client decodes what the server encodes, and that malformed messages are refused.
- **Publishing:** owner steps are in [PUBLISHING.md](PUBLISHING.md).

**Offline compile check** against the game's assemblies: build the two `.cs` files as a net48 library at `LangVersion` 6 with warnings as errors. Reference `VRage`, `VRage.Game`, `VRage.Library`, `Sandbox.Common` and `Sandbox.Game` from `C:\Program Files (x86)\Steam\steamapps\common\SpaceEngineersDedicatedServer\DedicatedServer64`. That passed with 0 warnings. The in-game whitelist check is PUBLISHING.md step 3.

**Player panel (lane L7).** The same mod also carries the in-game Heimdall panel: `HeimdallPanelSession.cs`, `HeimdallPanelScreen.cs` and the wire `HeimdallPanelMessage.cs` on channel 18515 (server half: `Heimdall.Native.Panel`, which links the same wire file). It shares no handler or state with the move part. Tests: `verification/Test-Panel.ps1`; owner client test: `verification/CLIENT-TEST-L7.md`.

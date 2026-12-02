using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;
using Heimdall.Native.Destination;

/// <summary>
/// Offline proof for the L1 slice A destination file rules. It compiles the
/// shipped StagingFiles.cs and exercises path confinement, size caps, the
/// atomic replace and the exclusive claim publish. No engine is needed.
/// </summary>
internal static class DestinationStagingTests
{
    private static int _failures;
    private static readonly List<string> Lines = new List<string>();

    private static void Check(string name, bool condition, string detail)
    {
        if (!condition)
        {
            _failures++;
        }

        Lines.Add(
            (condition ? "pass " : "fail ") + name +
            (string.IsNullOrEmpty(detail) ? string.Empty : " detail=" + detail));
    }

    private static void Refused(string name, string staging, string payload, string expected)
    {
        string reason;
        var resolved = StagingFiles.ResolveInside(staging, payload, out reason);
        Check(name, resolved == null && reason == expected, "resolved=" + (resolved ?? "null") + " reason=" + reason);
    }

    private static int Main(string[] args)
    {
        if (args.Length != 2)
        {
            Console.Error.WriteLine("usage: HeimdallDestinationStagingTests <scratch-dir> <summary.json>");
            return 2;
        }

        var root = Path.GetFullPath(args[0]);
        var summaryPath = args[1];
        var inbox = Path.Combine(root, "inbox");
        Directory.CreateDirectory(inbox);
        var outside = Path.Combine(root, "outside.bin");
        File.WriteAllBytes(outside, new byte[] { 1, 2, 3 });

        // Path confinement.
        string reason;
        var inside = StagingFiles.ResolveInside(inbox, "payload-0001.bin", out reason);
        Check(
            "plain-name-resolves-inside",
            inside != null && string.Equals(Path.GetDirectoryName(inside), inbox, StringComparison.OrdinalIgnoreCase),
            inside);
        Refused("parent-traversal-backslash", inbox, "..\\outside.bin", StagingFiles.ReasonNameInvalid);
        Refused("parent-traversal-slash", inbox, "../outside.bin", StagingFiles.ReasonNameInvalid);
        Refused("dot-dot", inbox, "..", StagingFiles.ReasonNameInvalid);
        Refused("dot", inbox, ".", StagingFiles.ReasonNameInvalid);
        Refused("absolute-path", inbox, outside, StagingFiles.ReasonNameInvalid);
        Refused("drive-relative", inbox, "C:outside.bin", StagingFiles.ReasonNameInvalid);
        Refused("unc-path", inbox, "\\\\server\\share\\x.bin", StagingFiles.ReasonNameInvalid);
        Refused("subdirectory", inbox, "sub/payload.bin", StagingFiles.ReasonNameInvalid);
        Refused("alternate-stream", inbox, "payload.bin:hidden", StagingFiles.ReasonNameInvalid);
        Refused("empty-name", inbox, string.Empty, StagingFiles.ReasonNameMissing);
        Refused("too-long", inbox, new string('a', StagingFiles.MaxNameLength + 1), StagingFiles.ReasonNameInvalid);
        Refused("no-staging-directory", null, "payload.bin", StagingFiles.ReasonOutsideStaging);

        // Size caps: refused, never truncated.
        var exact = Path.Combine(inbox, "exact.bin");
        File.WriteAllBytes(exact, new byte[16]);
        var bytes = StagingFiles.ReadCapped(exact, 16, out reason);
        Check("read-at-cap", bytes != null && bytes.Length == 16 && reason == null, reason);
        bytes = StagingFiles.ReadCapped(exact, 15, out reason);
        Check("read-over-cap-refused", bytes == null && reason == StagingFiles.ReasonTooLarge, reason);
        var empty = Path.Combine(inbox, "empty.bin");
        File.WriteAllBytes(empty, new byte[0]);
        bytes = StagingFiles.ReadCapped(empty, 16, out reason);
        Check("read-empty-refused", bytes == null && reason == StagingFiles.ReasonEmpty, reason);
        bytes = StagingFiles.ReadCapped(Path.Combine(inbox, "absent.bin"), 16, out reason);
        Check("read-missing-refused", bytes == null && reason == StagingFiles.ReasonMissing, reason);
        var big = Path.Combine(inbox, "big.bin");
        using (var stream = new FileStream(big, FileMode.Create))
        {
            stream.SetLength(StagingFiles.MaxPayloadBytes + 1);
        }

        bytes = StagingFiles.ReadCapped(big, StagingFiles.MaxPayloadBytes, out reason);
        Check("payload-cap-4mib", bytes == null && reason == StagingFiles.ReasonTooLarge, reason);

        // Atomic replace: no delete window, the content is the new one.
        var target = Path.Combine(root, "request.json");
        StagingFiles.PublishReplace(target, "{\"v\":1}");
        Check("replace-creates", File.ReadAllText(target) == "{\"v\":1}", null);
        StagingFiles.PublishReplace(target, "{\"v\":2}");
        Check("replace-overwrites", File.ReadAllText(target) == "{\"v\":2}", null);
        Check("replace-leaves-no-temporary", !File.Exists(target + ".tmp"), null);

        // A reader that holds the target open (FileShare.Delete is how the
        // engine-thread poller reads) still sees a whole file.
        using (var held = new FileStream(target, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
        {
            StagingFiles.PublishReplace(target, "{\"v\":3}");
            var buffer = new byte[held.Length];
            held.Read(buffer, 0, buffer.Length);
            Check("replace-old-reader-sees-whole-old-file", Encoding.UTF8.GetString(buffer) == "{\"v\":2}", null);
        }

        Check("replace-new-content", File.ReadAllText(target) == "{\"v\":3}", null);

        // Publishing an engine-written staging file (Spawn's payload path).
        var payloadTarget = Path.Combine(root, "payload-41.pb");
        var payloadStaging = payloadTarget + ".part.pb";
        File.WriteAllBytes(payloadStaging, new byte[] { 1, 2 });
        StagingFiles.PublishFile(payloadStaging, payloadTarget);
        File.WriteAllBytes(payloadStaging, new byte[] { 3, 4, 5 });
        StagingFiles.PublishFile(payloadStaging, payloadTarget);
        Check(
            "publish-file-replaces-existing",
            File.ReadAllBytes(payloadTarget).Length == 3 && !File.Exists(payloadStaging),
            null);

        // Exclusive publish: first wins, second never overwrites.
        var claim = Path.Combine(root, "activation-claim.json");
        Check("exclusive-first", StagingFiles.PublishExclusive(claim, "first"), null);
        Check("exclusive-second-refused", !StagingFiles.PublishExclusive(claim, "second"), null);
        Check("exclusive-keeps-first", File.ReadAllText(claim) == "first", null);
        Check("exclusive-leaves-no-temporary", !File.Exists(claim + ".tmp"), null);

        // The activation claim store uses the exclusive publish.
        var claimDirectory = Path.Combine(root, "claims");
        var store = new ActivationClaimStore(claimDirectory, "attempt-a");
        Check("claim-first-allowed", store.TryClaim("aa"), store.LastReason);
        var reopened = new ActivationClaimStore(claimDirectory, "attempt-a");
        Check(
            "claim-second-refused",
            !reopened.TryClaim("aa") && reopened.LastReason == ActivationClaimStore.ReasonAlreadyDispatched,
            reopened.LastReason);
        Check("claim-records-attempt", reopened.ClaimedAttempt() == "attempt-a", reopened.ClaimedAttempt());

        var summary = new Dictionary<string, object>
        {
            { "schema", "heimdall.destination-staging-tests.v1" },
            { "cases", Lines.Count },
            { "failures", _failures },
            { "passed", _failures == 0 },
            { "results", Lines }
        };
        File.WriteAllText(summaryPath, new JavaScriptSerializer().Serialize(summary), new UTF8Encoding(false));
        foreach (var line in Lines)
        {
            Console.WriteLine(line);
        }

        Console.WriteLine(
            "destination-staging-tests cases=" + Lines.Count.ToString(CultureInfo.InvariantCulture) +
            " failures=" + _failures.ToString(CultureInfo.InvariantCulture));
        return _failures == 0 ? 0 : 1;
    }
}

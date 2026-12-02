using System;
using System.Collections.Generic;
using System.IO;
using System.Net;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;

namespace Heimdall.Native.Destination
{
    /// <summary>One HTTP exchange. Status 0 means no HTTP response arrived.</summary>
    public sealed class BridgeResponse
    {
        public int Status;
        public string Body;
        public string Error;

        public bool TransportFailed
        {
            get { return Status == 0; }
        }
    }

    /// <summary>The wire. Swappable so the retry and pipeline rules can be tested offline.</summary>
    public interface IBridgeTransport
    {
        BridgeResponse Send(string method, string url, string authorization, string body, int timeoutMilliseconds);
    }

    public enum BridgeOutcome
    {
        /// <summary>2xx: the Controller applied (or replayed) the request.</summary>
        Accepted,

        /// <summary>A definitive refusal (4xx other than 408/429): nothing changed.</summary>
        Refused,

        /// <summary>No definitive answer after every retry. The request may have been applied.</summary>
        Uncertain
    }

    public sealed class BridgeResult
    {
        public BridgeOutcome Outcome;
        public int Status;
        public string Body;
        public string Error;
        public int Attempts;

        /// <summary>The response body parsed as a JSON object, or null.</summary>
        public Dictionary<string, object> Json;

        public string Field(string key)
        {
            object value;
            return Json != null && Json.TryGetValue(key, out value) && value != null
                ? Convert.ToString(value, System.Globalization.CultureInfo.InvariantCulture)
                : string.Empty;
        }
    }

    /// <summary>
    /// Plain loopback HttpWebRequest: no proxy, no redirects, no keep-alive, no
    /// Origin header, and a capped response body.
    /// </summary>
    public sealed class HttpBridgeTransport : IBridgeTransport
    {
        // An offer carries up to the payload cap as hex, plus its JSON envelope.
        public const int MaxResponseBytes = (int)(StagingFiles.MaxPayloadBytes * 2) + 256 * 1024;

        public BridgeResponse Send(string method, string url, string authorization, string body, int timeoutMilliseconds)
        {
            try
            {
                var request = (HttpWebRequest)WebRequest.Create(url);
                request.Method = method;
                request.Proxy = null;
                request.AllowAutoRedirect = false;
                request.KeepAlive = false;
                request.Timeout = timeoutMilliseconds;
                request.ReadWriteTimeout = timeoutMilliseconds;
                request.Accept = "application/json";
                request.Headers[HttpRequestHeader.Authorization] = authorization;
                if (body != null)
                {
                    var bytes = new UTF8Encoding(false).GetBytes(body);
                    request.ContentType = "application/json";
                    request.ContentLength = bytes.Length;
                    using (var stream = request.GetRequestStream())
                    {
                        stream.Write(bytes, 0, bytes.Length);
                    }
                }

                using (var response = (HttpWebResponse)request.GetResponse())
                {
                    return Read(response);
                }
            }
            catch (WebException error)
            {
                var response = error.Response as HttpWebResponse;
                if (response != null)
                {
                    using (response)
                    {
                        return Read(response);
                    }
                }

                return new BridgeResponse { Status = 0, Error = error.Status.ToString() };
            }
            catch (Exception error)
            {
                return new BridgeResponse { Status = 0, Error = error.GetType().Name };
            }
        }

        private static BridgeResponse Read(HttpWebResponse response)
        {
            var result = new BridgeResponse { Status = (int)response.StatusCode };
            using (var stream = response.GetResponseStream())
            using (var buffer = new MemoryStream())
            {
                if (stream != null)
                {
                    var chunk = new byte[8192];
                    int read;
                    while ((read = stream.Read(chunk, 0, chunk.Length)) > 0)
                    {
                        if (buffer.Length + read > MaxResponseBytes)
                        {
                            return new BridgeResponse { Status = 0, Error = "response-too-large" };
                        }

                        buffer.Write(chunk, 0, read);
                    }
                }

                result.Body = new UTF8Encoding(false).GetString(buffer.ToArray());
            }

            return result;
        }
    }

    /// <summary>
    /// The plugin's Controller client. It is used only from the background
    /// worker thread, never from the game tick. Every retry sends the exact same
    /// bytes (same requestId), so a retry after a lost reply replays rather than
    /// re-applies.
    /// </summary>
    public sealed class BridgeClient
    {
        private readonly BridgeCredential _credential;
        private readonly IBridgeTransport _transport;
        private readonly WaitHandle _stop;
        private readonly int _maxAttempts;
        private readonly int _backoffMilliseconds;
        private readonly int _timeoutMilliseconds;

        public BridgeClient(
            BridgeCredential credential,
            IBridgeTransport transport,
            WaitHandle stop,
            int maxAttempts,
            int backoffMilliseconds,
            int timeoutMilliseconds)
        {
            if (credential == null)
            {
                throw new ArgumentNullException("credential");
            }

            _credential = credential;
            _transport = transport ?? new HttpBridgeTransport();
            _stop = stop;
            _maxAttempts = Math.Max(1, maxAttempts);
            _backoffMilliseconds = Math.Max(0, backoffMilliseconds);
            _timeoutMilliseconds = Math.Max(100, timeoutMilliseconds);
        }

        public BridgeCredential Credential
        {
            get { return _credential; }
        }

        public BridgeResult Get(string path)
        {
            return Send("GET", path, null);
        }

        public BridgeResult Post(string path, Dictionary<string, object> body)
        {
            return Send("POST", path, Serializer().Serialize(body));
        }

        /// <summary>Any method with an already-serialized JSON body (or null). Same retry rules.</summary>
        public BridgeResult Request(string method, string path, string jsonBody)
        {
            return Send(method, path, jsonBody);
        }

        private BridgeResult Send(string method, string path, string body)
        {
            var url = _credential.Controller + path;
            var result = new BridgeResult { Outcome = BridgeOutcome.Uncertain };
            for (var attempt = 1; attempt <= _maxAttempts; attempt++)
            {
                result.Attempts = attempt;
                var response = _transport.Send(method, url, _credential.AuthorizationHeader, body, _timeoutMilliseconds);
                result.Status = response.Status;
                result.Body = response.Body;
                result.Error = response.Error;
                if (!Retryable(response.Status))
                {
                    result.Outcome = response.Status >= 200 && response.Status < 300
                        ? BridgeOutcome.Accepted
                        : BridgeOutcome.Refused;
                    result.Json = ParseObject(response.Body);
                    return result;
                }

                if (attempt < _maxAttempts && Wait(_backoffMilliseconds << (attempt - 1)))
                {
                    break;
                }
            }

            result.Outcome = BridgeOutcome.Uncertain;
            result.Json = ParseObject(result.Body);
            return result;
        }

        /// <summary>No answer, a timeout, throttling or a server-side failure: try again with the same bytes.</summary>
        public static bool Retryable(int status)
        {
            return status == 0 || status == 408 || status == 429 || status >= 500;
        }

        /// <summary>Wait, returning true if the worker is stopping.</summary>
        private bool Wait(int milliseconds)
        {
            if (_stop == null)
            {
                Thread.Sleep(milliseconds);
                return false;
            }

            return _stop.WaitOne(milliseconds);
        }

        /// <summary>The default 2 MiB JSON limit is below a full payload in hex.</summary>
        public static JavaScriptSerializer Serializer()
        {
            return new JavaScriptSerializer { MaxJsonLength = int.MaxValue };
        }

        private static Dictionary<string, object> ParseObject(string body)
        {
            if (string.IsNullOrEmpty(body))
            {
                return null;
            }

            try
            {
                return Serializer().Deserialize<Dictionary<string, object>>(body);
            }
            catch (Exception)
            {
                return null;
            }
        }
    }
}

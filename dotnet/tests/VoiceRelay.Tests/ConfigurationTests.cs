using System.Net;
using System.Text;
using Microsoft.AspNetCore.Mvc.Testing;
using Xunit;

namespace VoiceRelay.Tests;

public sealed class ConfigurationTests
{
    [Fact]
    public async Task Secret_dir_keys_are_loaded_and_used_for_authorization()
    {
        string dir = Path.Combine(Path.GetTempPath(), "voice-relay-secrets-" + Guid.NewGuid().ToString("N")[..8]);
        Directory.CreateDirectory(dir);
        try
        {
            const string bridge = "file-bridge-key-0123456789abcdefghijklmn";
            const string cpa = "file-cpa-key-xyz";
            await File.WriteAllTextAsync(Path.Combine(dir, "bridge_key"), bridge + "\n");
            await File.WriteAllTextAsync(Path.Combine(dir, "cpa_key"), cpa + "\n");

            using var factory = new WebApplicationFactory<Program>().WithWebHostBuilder(builder =>
            {
                builder.UseSetting("VOICE_SECRET_DIR", dir);
                builder.UseSetting("VOICE_MODE", "frameless");
                builder.UseSetting("CPA_ORIGIN", "http://127.0.0.1:1");
            });
            using var client = factory.CreateClient();



            var health = await client.GetAsync("/healthz");
            Assert.Equal(HttpStatusCode.OK, health.StatusCode);

            using var wrong = new HttpRequestMessage(HttpMethod.Post, "/v1/live/sessions")
            {
                Content = new StringContent(TestConstants.ValidOffer, Encoding.UTF8, "application/json"),
            };
            wrong.Headers.Authorization = new System.Net.Http.Headers.AuthenticationHeaderValue("Bearer", "not-the-file-key");
            var wrongResponse = await client.SendAsync(wrong);
            Assert.Equal(HttpStatusCode.Unauthorized, wrongResponse.StatusCode);

            using var ok = new HttpRequestMessage(HttpMethod.Post, "/v1/live/sessions")
            {
                Content = new StringContent(TestConstants.ValidOffer, Encoding.UTF8, "application/json"),
            };
            ok.Headers.Authorization = new System.Net.Http.Headers.AuthenticationHeaderValue("Bearer", bridge);
            var okResponse = await client.SendAsync(ok);
            Assert.Equal(HttpStatusCode.BadGateway, okResponse.StatusCode);
        }
        finally
        {
            try { Directory.Delete(dir, true); } catch { }
        }
    }


}

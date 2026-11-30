using System.Net.Security;
using System.Security.Cryptography.X509Certificates;
using System.Text.Json;
using Corfedo.Engine.Protocol.V1;
using Google.Protobuf;
using Grpc.Core;
using Grpc.Net.Client;

internal static class RpcChecks
{
    private sealed record Fixture(string Endpoint, string Ca, string Certificate, string Key, string Tenant, ulong RepositoryId,
        Dictionary<string, string> Files, int Shards, string BuildId, uint Attempt);

    public static async Task Run(string path)
    {
        var fixture = JsonSerializer.Deserialize<Fixture>(await File.ReadAllTextAsync(path),
            new JsonSerializerOptions { PropertyNameCaseInsensitive = true }) ?? throw new Exception("missing fixture");
        Check(fixture.Shards > 1, "fixture must have multiple shards");
        // The fixture's server certificate is issued by a test CA that only this client trusts; the client presents the
        // Gateway identity the node accepts.
        var policy = new X509ChainPolicy { TrustMode = X509ChainTrustMode.CustomRootTrust, RevocationMode = X509RevocationMode.NoCheck };
        policy.CustomTrustStore.Add(X509Certificate2.CreateFromPem(File.ReadAllText(fixture.Ca)));
        using var gateway = X509Certificate2.CreateFromPemFile(fixture.Certificate, fixture.Key);
        using var handler = new SocketsHttpHandler { SslOptions = new SslClientAuthenticationOptions
            { CertificateChainPolicy = policy, ClientCertificates = new X509CertificateCollection { gateway } } };
        using var channel = GrpcChannel.ForAddress(fixture.Endpoint, new GrpcChannelOptions { HttpHandler = handler, DisposeHttpClient = false });
        var client = new EngineQuery.EngineQueryClient(channel);
        var scope = new ReadScope { TenantId = ByteString.CopyFrom(Guid.Parse(fixture.Tenant).ToByteArray(bigEndian: true)) };
        scope.RepositoryIds.Add(fixture.RepositoryId);
        var pin = new BuildPin { RepositoryId = fixture.RepositoryId, Build = new() { BuildId = ByteString.CopyFrom(Guid.Parse(fixture.BuildId).ToByteArray(bigEndian: true)), Attempt = fixture.Attempt } };
        var request = new SearchRequest
        {
            Scope = scope,
            Builds = WireCases.Pins(pin),
            Query = new SearchAst { MatchAll = new MatchAllNode() },
            Options = new SearchOptions { PageSize = 1, SnippetBytes = 256, MaxFileBytes = 4096 },
            Budget = Budget()
        };
        foreach (var length in new[] { 0, 15, 16, 17 })
        {
            var invalid = request.Clone();
            invalid.Builds.BuildIds = ByteString.CopyFrom(new byte[length]);
            await ExpectCode(client.SearchAsync(invalid, Options(new Metadata())), StatusCode.InvalidArgument);
            invalid = request.Clone(); invalid.Scope.TenantId = ByteString.CopyFrom(new byte[length]);
            await ExpectCode(client.SearchAsync(invalid, Options(new Metadata())), StatusCode.InvalidArgument);
        }
        var seen = new HashSet<string>(StringComparer.Ordinal);
        HydrateTarget? firstReference = null;
        string? firstPath = null;
        var pages = 0;
        ByteString? previous = null;
        while (true)
        {
            var page = (await client.SearchAsync(request, Options(new Metadata()))).Page
                ?? throw new Exception("search did not return page");
            Check(page.Execution is not null && page.Execution.PartialReasons.Count == 0,
                $"search page incomplete: summary={page.Execution}");
            Check(page.Results.Count == 1, "page size not honored");
            var hit = page.Results[0].File ?? throw new Exception("file result required");
            Check(fixture.Files.TryGetValue(hit.File.Path, out var content), $"unexpected path: {hit.File.Path}");
            Check(seen.Add(hit.File.Path), $"duplicate path: {hit.File.Path}");
            var position = hit.Position ?? throw new Exception("missing position");
            Check(position.RepositoryId == pin.RepositoryId && position.Partition < fixture.Shards, "invalid hit position");
            Check(!hit.Order.IsEmpty, "missing order key");
            Check(previous is null || previous.Span.SequenceCompareTo(hit.Order.Span) < 0, "order keys must increase across pages");
            previous = hit.Order;
            var reference = new HydrateTarget { File = position, Range = new() { Start = 0, End = 0 } };
            Check(hit.ContentMatch is null, "MatchAll must not invent source offsets");
            Check(hit.FileLength == (ulong)System.Text.Encoding.UTF8.GetByteCount(content!), "file size mismatch");
            firstReference ??= reference.Clone();
            firstPath ??= hit.File.Path;
            pages++;
            if (page.Next.IsEmpty) break;
            Check(page.Next.Equals(hit.Order), "a full page continues after its last result");
            Check(pages < fixture.Files.Count, "too many pages");
            request.After = page.Next;
        }
        Check(pages == fixture.Files.Count && seen.SetEquals(fixture.Files.Keys), "missing result path");
        Check(firstReference is not null, "missing hydration reference");
        var hydrate = new HydrateRequest { Scope = scope, Builds = WireCases.Pins(pin), SnippetBytes = 256, Budget = Budget() };
        hydrate.Targets.Add(firstReference);
        var hydrated = await client.HydrateAsync(hydrate, Options(new Metadata()));
        Check(hydrated.Matches.Count == 1 && hydrated.Matches[0].Status == ReadStatus.Found,
            "hydrate did not find original match");
        var match = hydrated.Matches[0];
        Check(match.Target.Equals(firstReference) && match.Path == firstPath &&
            fixture.Files.TryGetValue(match.Path, out var hydratedSource) &&
            match.Snippet == hydratedSource &&
            match.Snippet.Contains("package_" + Path.GetFileNameWithoutExtension(match.Path),
                StringComparison.Ordinal), "hydrated result mismatch");
        var contentClient = new EngineContent.EngineContentClient(channel);
        var read = await contentClient.ReadFileAsync(new ReadFileRequest { Scope = scope, File = new FileReference { Build = pin, Path = firstPath },
            Lines = new LineRange { Start = 1 }, MaxBytes = 65536 }, Options(new Metadata()));
        Check(read.Status == ReadStatus.Found && read.Content.ToStringUtf8() == fixture.Files[firstPath!] && read.StartLine == 1 &&
            read.EndLine == read.LineCount && !read.Truncated && !read.LastLinePartial, "path-addressed line read mismatch");
        foreach (var projection in new[] { SearchResultType.FileMatch, SearchResultType.FileName, SearchResultType.Repository })
        {
            var substring = request.Clone();
            substring.After = ByteString.Empty;
            substring.Query = new SearchAst { Literal = new LiteralNode { Text = "SEARCH", CaseMode = CaseMode.No } };
            substring.Options.ResultType = projection;
            substring.Options.PageSize = 10;
            substring.Options.SnippetBytes = 0;
            var page = (await client.SearchAsync(substring, Options(new Metadata()))).Page
                ?? throw new Exception("substring search did not return page");
            Check(page.ResultType == projection && page.Execution.PartialReasons.Count == 0, "projection incomplete");
            var expected = projection == SearchResultType.Repository ? 1 : fixture.Files.Count;
            Check(page.Next.IsEmpty && page.Results.Count == expected, "projected results mismatch");
            foreach (var row in page.Results)
            {
                if (projection == SearchResultType.Repository)
                {
                    Check(row.Repository is not null && row.Repository.RepositoryId == fixture.RepositoryId && !row.Repository.Order.IsEmpty,
                        "repository result mismatch");
                    continue;
                }
                var file = row.File ?? throw new Exception("file projection required");
                Check(fixture.Files.TryGetValue(file.File.Path, out var source), "foreign projected path");
                if (projection == SearchResultType.FileName)
                    Check(file.ContentMatch is null, "FileName must omit content");
                else
                {
                    var data = file.ContentMatch ?? throw new Exception("missing content ranges");
                    var start = source!.IndexOf("search", StringComparison.Ordinal);
                    Check(data.Ranges.Count == 1 && data.Ranges[0].Start == (ulong)start && data.Ranges[0].End == (ulong)(start + 6), "substring byte range mismatch");
                    Check(data.Chunks.Count == 0 && !data.RangesTruncated, "zero snippet budget must preserve ranges only");
                }
            }
            substring.Query.Literal.CaseMode = CaseMode.Yes;
            page = (await client.SearchAsync(substring, Options(new Metadata()))).Page;
            Check(page.Next.IsEmpty && page.Results.Count == 0, "case-sensitive substring mismatch");
        }
        // A text node finds every file whose identifiers start with its word, and the tally of the
        // same query counts those files.
        var words = request.Clone();
        words.After = ByteString.Empty;
        words.Query = new SearchAst { Text = new TextNode { Text = "searchable" } };
        words.Options.PageSize = 10;
        var wordsPage = (await client.SearchAsync(words, Options(new Metadata()))).Page
            ?? throw new Exception("text search did not return page");
        Check(wordsPage.Execution.PartialReasons.Count == 0 && wordsPage.Next.IsEmpty && wordsPage.Results.Count == fixture.Files.Count,
            $"text search mismatch: {wordsPage}");
        var wordsTally = (await client.TallyAsync(new TallyRequest { Scope = scope, Builds = WireCases.Pins(pin), Query = words.Query,
            MaxFileBytes = 4096, Budget = Budget() }, Options(new Metadata()))).Step
            ?? throw new Exception("text tally did not return a step");
        Check(wordsTally.Next.IsEmpty && wordsTally.Files == (ulong)wordsPage.Results.Count, $"text tally mismatch: {wordsTally}");
        // A tally counts the files the search returned, in one complete step.
        var tally = new TallyRequest { Scope = scope, Builds = WireCases.Pins(pin), Query = new SearchAst { MatchAll = new MatchAllNode() },
            MaxFileBytes = 4096, Budget = Budget() };
        var counted = (await client.TallyAsync(tally, Options(new Metadata()))).Step
            ?? throw new Exception("tally did not return a step");
        Check(counted.Next.IsEmpty && counted.Execution.PartialReasons.Count == 0, $"tally incomplete: {counted}");
        Check(counted.Files == (ulong)fixture.Files.Count && counted.Repositories.Count == 1
            && counted.Repositories[0].RepositoryId == fixture.RepositoryId && counted.Repositories[0].Files == counted.Files
            && counted.Languages.Sum(l => (long)l.Files) == fixture.Files.Count, $"tally counts mismatch: {counted}");
        var stalled = (await client.TallyAsync(new TallyRequest(tally) { Budget = new ExecutionBudget { DeadlineMs = 5000, MaxWorkUnits = 1 } },
            Options(new Metadata()))).NoProgress ?? throw new Exception("an exhausted tally did not return no_progress");
        Check(stalled.Reason == PartialReason.WorkLimit, $"unexpected tally no_progress: {stalled}");
        // With the smallest budget, in steps of 10 units, whose every step progresses, the steps
        // followed through next add up to the complete tally.
        var walked = false;
        for (ulong units = 10; units < 100_000 && !walked; units += 10)
        {
            var step = new TallyRequest(tally) { Budget = new ExecutionBudget { DeadlineMs = 5000, MaxWorkUnits = units } };
            ulong files = 0, steps = 0;
            var languages = new Dictionary<string, ulong>();
            while (true)
            {
                var response = await client.TallyAsync(step, Options(new Metadata()));
                if (response.Step is null) break;
                steps++;
                files += response.Step.Files;
                foreach (var language in response.Step.Languages)
                    languages[language.Language] = languages.GetValueOrDefault(language.Language) + language.Files;
                if (response.Step.Next.IsEmpty)
                {
                    walked = true;
                    Check(steps > 1, "the smallest progressing budget stops a step");
                    Check(files == counted.Files && languages.Count == counted.Languages.Count
                        && counted.Languages.All(l => languages[l.Language] == l.Files), "tally steps do not add up");
                    break;
                }
                Check(response.Step.Execution.PartialReasons.Contains(PartialReason.WorkLimit), "a step with next names its stop");
                step.After = response.Step.Next;
            }
        }
        Check(walked, "no budget walked the tally");
        // A search order key is no tally position, and a tally key no search position.
        var tallyKey = ByteString.CopyFrom(Convert.FromHexString("06" + fixture.RepositoryId.ToString("x16") + "0000000000000000"));
        await ExpectCode(client.SearchAsync(new SearchRequest(request) { After = tallyKey }, Options(new Metadata())), StatusCode.InvalidArgument);
        await ExpectCode(client.TallyAsync(new TallyRequest(tally) { After = previous! }, Options(new Metadata())), StatusCode.InvalidArgument);
        // A work budget that cannot pass the request's position returns the stop as a result.
        var exhausted = new SearchRequest(request) { After = ByteString.Empty, Budget = new ExecutionBudget { DeadlineMs = 5000, MaxWorkUnits = 1 } };
        var stopped = (await client.SearchAsync(exhausted, Options(new Metadata()))).NoProgress
            ?? throw new Exception("an exhausted search did not return no_progress");
        Check(stopped.Reason == PartialReason.WorkLimit && stopped.Execution.PartialReasons.Contains(PartialReason.WorkLimit)
            && stopped.Execution.ArtifactsExamined == 0, $"unexpected no_progress: {stopped}");
        var metadata = request.Clone();
        metadata.After = ByteString.Empty;
        metadata.Query = new SearchAst { Regex = new RegexNode { Pattern = "^src/", Field = QueryField.Path, CaseMode = CaseMode.Yes } };
        metadata.Options.ResultType = SearchResultType.FileName;
        metadata.Options.PageSize = 10;
        metadata.Options.MaxFileBytes = 1;
        var metadataPage = (await client.SearchAsync(metadata, Options(new Metadata()))).Page;
        Check(metadataPage.Execution.PartialReasons.Count == 0 && metadataPage.Next.IsEmpty && metadataPage.Results.Count == fixture.Files.Count,
            "metadata search must not apply content policy");
        // An order key continues only its own projection.
        metadata.After = metadataPage.Results[0].File.Order;
        metadata.Options.ResultType = SearchResultType.FileMatch;
        await ExpectCode(client.SearchAsync(metadata, Options(new Metadata())), StatusCode.InvalidArgument);
        // A caller without a Gateway certificate is refused at the handshake.
        using (var anonymousHandler = new SocketsHttpHandler { SslOptions = new SslClientAuthenticationOptions { CertificateChainPolicy = policy } })
        using (var anonymous = GrpcChannel.ForAddress(fixture.Endpoint, new GrpcChannelOptions { HttpHandler = anonymousHandler, DisposeHttpClient = false }))
        {
            var served = false;
            try { await new EngineQuery.EngineQueryClient(anonymous).SearchAsync(new SearchRequest(request) { After = ByteString.Empty }, Options(new Metadata())); served = true; }
            catch (RpcException) { }
            Check(!served, "a caller without a client certificate was served");
        }
        var denied = new SearchRequest(request) { Scope = new ReadScope { TenantId = ByteString.CopyFrom(Guid.Parse(fixture.Tenant).ToByteArray(bigEndian: true)) },
            After = ByteString.Empty };
        await ExpectCode(client.SearchAsync(denied, Options(new Metadata())), StatusCode.PermissionDenied);
        Console.WriteLine($"packaged .NET gRPC client verified {pages} pages across {fixture.Shards} Rust shards, literal case/ranges, a text query, all projections and the tally");
    }

    private static ExecutionBudget Budget() => new() { DeadlineMs = 5000, MaxWorkUnits = 256UL * 1024 * 1024 };
    private static CallOptions Options(Metadata metadata) => new(metadata, deadline: DateTime.UtcNow.AddSeconds(5));
    private static async Task ExpectCode<TResponse>(AsyncUnaryCall<TResponse> call, StatusCode expected)
    {
        try { await call; }
        catch (RpcException error) when (error.StatusCode == expected) { return; }
        throw new Exception($"expected gRPC {expected}");
    }
    private static void Check(bool condition, string message)
    {
        if (!condition) throw new Exception(message);
    }
}

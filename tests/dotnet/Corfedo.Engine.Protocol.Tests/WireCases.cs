using Corfedo.Engine.Protocol.V1;
using Google.Protobuf;
using Google.Protobuf.WellKnownTypes;

internal static class WireCases
{
    private const string Tenant = "11111111-2222-4333-8444-555555555555";
    private const string Build = "21111111-2222-4333-8444-555555555555";
    private const string ArtifactId = "31111111-2222-4333-8444-555555555555";
    private static ByteString Uuid(string value) => ByteString.CopyFrom(Guid.Parse(value).ToByteArray(bigEndian: true));
    private static BuildPin Pin() => new() { RepositoryId = ulong.MaxValue, Build = Content().Build };
    /// <summary>The pins as the three equal-length lists of <see cref="BuildPins"/>.</summary>
    internal static BuildPins Pins(params BuildPin[] pins) => new()
    {
        RepositoryIds = { pins.Select(p => p.RepositoryId) },
        BuildIds = ByteString.CopyFrom(pins.SelectMany(p => p.Build.BuildId.ToByteArray()).ToArray()),
        Attempts = { pins.Select(p => p.Build.Attempt) },
    };
    private static ContentIdentity Content() => new() { TenantId = Uuid(Tenant), RepositoryId = ulong.MaxValue,
        Build = new() { BuildId = Uuid(Build), Attempt = 2 }, SourceRevision = new string('a', 40) };
    private static NodeIdentity Node() => new() { NodeId = "node.eu-1", Incarnation = Uuid("41111111-2222-4333-8444-555555555555") };
    private static ArtifactReference Artifact(ArtifactKind kind) => new() { ArtifactId = Uuid(ArtifactId), Content = Content(), Kind = kind,
        FormatVersion = 1, Partition = kind == ArtifactKind.Shard ? new() { Ordinal = 0, Count = 1 } : null,
        Sha256 = ByteString.CopyFrom(Enumerable.Range(0, 32).Select(n => (byte)n).ToArray()), SizeBytes = 1234,
        Location = new() { Backend = "local", Key = "builds/my artifact.corfedo" },
        ResidentBytes = kind is ArtifactKind.Shard ? 65_536UL : 0 };
    private static SearchAst Literal(QueryField? field)
    {
        var term = new LiteralNode { Text = "HttpClient", CaseMode = CaseMode.Yes };
        if (field.HasValue) term.Field = field.Value;
        return new() { Literal = term };
    }
    private static AttemptAuthority Authority() => new() { Node = Node(), Build = Content().Build };
    public static Dictionary<string, IMessage> Create()
    {
        var cases = new Dictionary<string, IMessage>
        {
            ["content"] = Content(),
            ["lease"] = new Lease { ExpiresAt = new Timestamp { Seconds = 1_800_000_000, Nanos = 1234 } },
            ["node"] = Node(),
            ["artifact"] = Artifact(ArtifactKind.Shard),
            ["scope-empty"] = new ReadScope { TenantId = Uuid(Tenant) },
            ["scope-wide"] = new ReadScope { TenantId = Uuid(Tenant), RepositoryIds = { 1, ulong.MaxValue } },
            ["query-all"] = new SearchAst { MatchAll = new MatchAllNode() },
            ["query-literal-absent"] = Literal(null),
            ["query-literal-content"] = Literal(QueryField.Content),
            ["query-literal-zero"] = Literal(QueryField.Unspecified),
            ["query-literal-unknown"] = Literal((QueryField)999),
            ["query-regex"] = new SearchAst { Regex = new RegexNode { Pattern = "^Test_", CaseMode = CaseMode.Yes } },
            ["query-complex"] = new SearchAst { AndNode = new BooleanNode { Children = {
                Literal(null), new SearchAst { NotNode = new NotNode { Inner = new SearchAst { Filter = new FilterNode { Language = "rust" } } } } } } },
            ["query-text"] = new SearchAst { AndNode = new BooleanNode { Children = {
                new SearchAst { Text = new TextNode { Text = "retry budget" } },
                new SearchAst { NotNode = new NotNode { Inner = new SearchAst { Text = new TextNode { Text = "tests" } } } },
                Literal(null) } } },
            ["completion-success"] = new CompleteBuildRequest { Authority = Authority(), CompletionId = Uuid("51111111-2222-4333-8444-555555555555"), Manifest = Artifact(ArtifactKind.BuildManifest) },
            ["completion-failure"] = new CompleteBuildRequest { Authority = Authority(), CompletionId = Uuid("51111111-2222-4333-8444-555555555555"),
                Failure = new BuildFailure { Kind = BuildFailureKind.Storage, Diagnostics = { new Diagnostic { Code = "storage", Message = "upload failed" } } } },
            ["build-manifest"] = new BuildManifest { Content = Content(), Artifacts = { Artifact(ArtifactKind.Shard), Artifact(ArtifactKind.Credentials) },
                Dependencies = DatasetStatus.Disabled,
                DiagnosticCounts = { new DiagnosticCount { Code = "binary-policy", Count = 3 }, new DiagnosticCount { Code = "file-omitted", Count = 1 } },
                CommittedAt = new Google.Protobuf.WellKnownTypes.Timestamp { Seconds = 1_760_967_125 }, Credentials = DatasetStatus.Complete, OutputRevision = 4 },
            ["diagnostic-absent"] = new Diagnostic { Code = "test", Message = "evidence" },
            ["diagnostic-present"] = new Diagnostic { Code = "test", Message = "evidence", Path = "src/my file.rs" },
            ["assignment"] = new AssignmentSnapshot { Node = Node(), SnapshotRevision = 10,
                Search = { new SearchPlacement { Artifact = Artifact(ArtifactKind.Shard), AssignmentRevision = 9 } } },
            ["indexer"] = new IndexerActivity { OccupiedSlots = 1, ActiveBuilds = { new ActiveBuild { Build = Content().Build, Phase = BuildPhase.Indexing } } },
            ["file-range"] = new ReadFileRequest { Scope = new ReadScope { TenantId = Uuid(Tenant), RepositoryIds = { ulong.MaxValue } }, Bytes = new ByteRange { Start = 0, End = 123 }, MaxBytes = 123 },
            ["file-lines"] = new ReadFileRequest { File = new() { Build = Pin(), Path = "src/My File.rs" }, Lines = new LineRange { Start = 1, End = uint.MaxValue }, MaxBytes = 123 },
        };
        for (int mode = 0; mode <= 2; mode++) cases[$"query-case-{mode}"] = new SearchAst { Literal = new LiteralNode { Text = "handle request", CaseMode = (CaseMode)mode } };
        for (int kind = 1; kind <= 13; kind++) cases[$"query-kind-{kind}"] = new SearchAst { Filter = new FilterNode { SymbolKind = (SymbolKind)kind } };
        cases["query-symbol-contains"] = new SearchAst { Filter = new FilterNode { SymbolName = new SymbolNameMatcher { Contains = new TextMatcher { Text = "Login", CaseMode = CaseMode.No } } } };
        cases["query-symbol-equals"] = new SearchAst { Filter = new FilterNode { SymbolName = new SymbolNameMatcher { ExactMatch = new TextMatcher { Text = "download", CaseMode = CaseMode.Yes } } } };
        cases["query-symbol-regex"] = new SearchAst { Filter = new FilterNode { SymbolName = new SymbolNameMatcher { Regex = new TextMatcher { Text = "^Test_", CaseMode = CaseMode.Yes } } } };
        cases["query-symbol-words"] = new SearchAst { Filter = new FilterNode { SymbolName = new SymbolNameMatcher { Words = new NameWords { Words = { "discount", "policy" }, Phrase = true } } } };
        cases["query-symbol-kinds"] = new SearchAst { Filter = new FilterNode { Symbol = new SymbolFilter { Name = new SymbolNameMatcher { Contains = new TextMatcher { Text = "route", CaseMode = CaseMode.No } },
            Kinds = { SymbolKind.Enum, SymbolKind.Class }, ExcludedKinds = { SymbolKind.Class } } } };
        var scope = new ReadScope { TenantId = Uuid(Tenant), RepositoryIds = { ulong.MaxValue } };
        var pin = Pin();
        var budget = new ExecutionBudget { DeadlineMs = 5000, MaxWorkUnits = 1_000_000 };
        var summary = new ExecutionSummary { WorkUnits = 123, ArtifactsExamined = 2, PartialReasons = { PartialReason.FilePolicySkip, PartialReason.OutputTruncated }, RetainedResults = 21,
            QueueUs = 40, ComputeUs = 1_250 };
        // The engine's order key of a file-match result at repository ulong.MaxValue, partition 0, file 0, of relevance 5
        // outside the ranked modules.
        var rank = ByteString.CopyFrom(Convert.FromHexString("017ffffffffffffffa00000064ffffffffffffffff0000000000000000"));
        // The engine's tally key of the same position.
        var tallyKey = ByteString.CopyFrom(Convert.FromHexString("06ffffffffffffffff0000000000000000"));
        var position = new FilePosition { RepositoryId = ulong.MaxValue };
        cases["serving-summary"] = summary;
        cases["serving-symbol"] = new SymbolRecord { Ordinal = 0, Name = "Alpha", Kind = SymbolKind.Function, Range = new() { Start = 0, End = 3 }, StartLine = 1, EndLine = 1 };
        cases["serving-search-request"] = new SearchRequest { Scope = scope, Query = Literal(null), Options = new() { PageSize = 20, SnippetBytes = 1024, MaxFileBytes = 1048576 },
            Budget = budget, Builds = Pins(pin), After = rank };
        var sourceChunk = new SourceChunk { Range = new ByteRange { Start = 0, End = 3 }, Content = "jwt", StartLine = 1, EndLine = 1 };
        sourceChunk.Highlights.Add(new ByteRange { Start = 0, End = 3 });
        var contentMatch = new SearchContentMatch();
        contentMatch.Ranges.Add(new ByteRange { Start = 0, End = 3 }); contentMatch.Chunks.Add(sourceChunk);
        var searchResult = new SearchResult { File = new FileSearchResult { Order = rank, Position = position,
            File = new FileReference { Build = Pin(), Path = "src/My File.rs" },
            FileLength = 3, Language = "rust", ContentMatch = contentMatch } };
        cases["serving-search-page"] = new SearchPage { ResultType = SearchResultType.FileMatch,
            Results = { searchResult }, Execution = summary, Next = rank, UnsearchedTexts = { "fn", "the é" } };
        cases["serving-search-no-progress"] = new SearchResponse { NoProgress = new NoSearchProgress { Reason = PartialReason.OutputTruncated, Execution = summary } };
        cases["serving-search-invalid-query"] = new SearchResponse { InvalidQuery = new InvalidQuery { Reason = QueryError.NoTerms } };
        cases["serving-tally-request"] = new TallyRequest { Scope = scope, Query = Literal(QueryField.Path), MaxFileBytes = 1048576, Budget = budget, Builds = Pins(pin), After = tallyKey };
        var stoppedSummary = summary.Clone();
        stoppedSummary.PartialReasons.Clear(); stoppedSummary.PartialReasons.Add(PartialReason.WorkLimit);
        cases["serving-tally-step"] = new TallyResponse { Step = new TallyStep { Files = 5003,
            Repositories = { new RepositoryTally { RepositoryId = 1, Files = 3 }, new RepositoryTally { RepositoryId = ulong.MaxValue, Files = 5000 } },
            Languages = { new LanguageTally { Language = "c++", Files = 1 }, new LanguageTally { Language = "rust", Files = 5002 } },
            Next = tallyKey, Execution = stoppedSummary, NextRepositoryId = ulong.MaxValue, UnsearchedTexts = { "fn" } } };
        cases["serving-tally-no-progress"] = new TallyResponse { NoProgress = new NoSearchProgress { Reason = PartialReason.Deadline, Execution = summary } };
        cases["serving-tally-missing-builds"] = new TallyResponse { MissingBuilds = new MissingSearchBuilds() };
        cases["serving-tally-invalid-query"] = new TallyResponse { InvalidQuery = new InvalidQuery { Reason = QueryError.InvalidRegex } };
        // The engine's order key of a declaration hit of relevance 5 at the same position, symbol ordinal 3.
        var symbolKey = ByteString.CopyFrom(Convert.FromHexString("057ffffffffffffffaffffffffffffffff000000000000000000000003"));
        cases["serving-lookup-request"] = new SymbolLookupRequest { Scope = scope, Builds = Pins(pin),
            Name = new SymbolNameMatcher { Contains = new TextMatcher { Text = "Login", CaseMode = CaseMode.No } }, Kind = SymbolKind.Class, PathRegex = "^src/",
            PageSize = 20, MaxFileBytes = 1048576, Budget = budget, Language = "rust", After = symbolKey };
        cases["serving-lookup-page"] = new SymbolLookupResponse { Page = new SymbolLookupPage {
            Hits = { new SymbolLookupHit { Target = new HydrateTarget { File = new() { RepositoryId = ulong.MaxValue }, Range = new() { Start = 1, End = 3 }, SymbolOrdinal = 3 }, Order = symbolKey } },
            Totals = new DeclarationTotals { Declarations = 5003,
                Repositories = { new RepositoryDeclarations { RepositoryId = 1, Declarations = 3 }, new RepositoryDeclarations { RepositoryId = ulong.MaxValue, Declarations = 5000 } },
                Languages = { new LanguageDeclarations { Language = "c++", Declarations = 1 }, new LanguageDeclarations { Language = "rust", Declarations = 5002 } } },
            Execution = summary, HasMore = true } };
        cases["serving-lookup-invalid-query"] = new SymbolLookupResponse { InvalidQuery = new InvalidQuery { Reason = QueryError.NameWordCount } };
        cases["serving-usages-invalid-query"] = new FindUsagesResponse { InvalidQuery = new InvalidQuery { Reason = QueryError.InvalidRegex } };
        cases["serving-chunks"] = new ReadChunksResponse { Status = ReadStatus.Found, Chunks = { new SourceChunk { Range = new() { Start = 0, End = 11 }, StartLine = 1, EndLine = 1,
            Content = "My File.rs\n", Highlights = { new ByteRange { Start = 0, End = 2 } } } }, Execution = summary };
        cases["runtime-build-assignment"] = new BuildAssignment {
            Content = Content(), Lease = new() { ExpiresAt = new() { Seconds = 1_800_000_000 } },
            CloneConfiguration = new() { Url = "https://example.invalid/corfedo.git", FetchRef = "refs/heads/main", Credential = new() { HttpBasic = new() { Username = "fixture-user", Password = "fixture-token" }, ExpiresAt = new() { Seconds = 1_800_000_000 } } },
            Policy = new() { BaseExcludes = { "**/.git/**" }, ExcludeOverrides = { "**/generated/**" }, IncludeOverrides = { "src/keep.rs" }, IncludeDependencyFiles = true, MaxFileBytes = 1024, MaxDependencyFileBytes = 2048, MaxPartitionBytes = 8192, IdentifierBudgetPerModule = 4096, ImportBudgetPerModule = 4096, DependenciesEnabled = true, MaskCredentials = true, StoredPatterns = { "**/*.lock" }, DenseMinFileBytes = 32 * 1024, DenseLongLineBytes = 20_000, DenseLongLinePercent = 30, DenseEncodedPercent = 30 },
            RepositoryName = "corfedo/service", OutputBackend = "local", OutputKeyPrefix = "builds/attempt",
            CredentialFingerprintKey = ByteString.CopyFrom(Enumerable.Range(0, 32).Select(i => (byte)i).ToArray())
        };
        cases["runtime-assignment-part"] = new AssignmentPart { Node = Node(), SnapshotRevision = 14, Part = 1, PartCount = 5,
            Search = { new SearchPlacement { Artifact = Artifact(ArtifactKind.Shard), AssignmentRevision = ulong.MaxValue } } };
        cases["runtime-readiness-part"] = new ReadinessPart { Node = Node(), SnapshotRevision = 14,
            Artifacts = { new ArtifactReadiness { ArtifactId = Artifact(ArtifactKind.Shard).ArtifactId, AssignmentRevision = ulong.MaxValue,
                State = PlacementState.Failed,
                Diagnostics = { new Diagnostic { Code = "load-memory-capacity", Message = "waiting for loaded data to free memory" } } } },
            Refusal = new AssignmentRefusal { SnapshotRevision = 15,
                Diagnostic = new Diagnostic { Code = "invalid-assignment", Message = "invalid assignment" } } };
        cases["runtime-assignment-refused"] = new ReportReadinessRequest { Node = Node(), SnapshotRevision = 13,
            Refusal = new AssignmentRefusal { SnapshotRevision = 14,
                Diagnostic = new Diagnostic { Code = "authority-capacity", Message = "authority records exceed the node's capacity" } } };
        foreach (var role in new[] { NodeRole.Search, NodeRole.Indexer })
        {
            var registration = new RegisterNodeRequest { Node = Node(), Role = role, EngineRelease = "0.0.1", SupportedProtocolVersions = { 1, 2 },
                SupportedArtifactFormats = { 1, 3 }, StorageBackends = { "local" }, Zone = "eu-central-1a" };
            if (role == NodeRole.Search) registration.Search = new() { ManagedMemoryBytes = 1024, MaxDiskBytes = 2048, MaxConcurrentLoads = 2, MaxAssignments = 16384, MaxArtifactBytes = 4096, MinOutputRevision = 15 };
            else registration.Indexer = new() { Slots = 2, MaxBuildMemoryBytes = 1024,
                CacheId = Uuid("33333333-3333-4333-8333-333333333333"), OutputRevision = 4 };
            cases[$"registration-{(int)role}"] = registration;
        }
        cases["registration-absent"] = new RegisterNodeRequest();
        cases["registration-accepted"] = new RegisterNodeResponse { Decision = LifecycleDecision.Accepted, HeartbeatIntervalMs = 5000,
            Selection = new() { ProtocolVersion = 1, ArtifactFormat = 1 } };
        for (var reason = 1; reason <= 5; reason++) cases[$"registration-rejected-{reason}"] = new RegisterNodeResponse {
            Decision = LifecycleDecision.Rejected, RejectionReason = (RegistrationRejectionReason)reason };
        foreach (var decision in new[] { 4, 5, 6, 7, 123 })
            cases[$"completion-decision-{decision}"] = new CompleteBuildResponse { Decision = (CompletionDecision)decision };
        var bounded = ((BuildAssignment)cases["runtime-build-assignment"]).Clone();
        bounded.MaxOutputBytes = ulong.MaxValue;
        cases["assignment-output-budget"] = bounded;
        var target = new HydrateTarget { File = new() { RepositoryId = ulong.MaxValue }, Range = new() { Start = 1, End = 3 }, SymbolOrdinal = 0 };
        cases["build-pin"] = Pin();
        cases["file-position"] = target.File;
        cases["hydrate-request"] = new HydrateRequest { Scope = scope, Builds = Pins(Pin()), Targets = { target }, SnippetBytes = 128, Budget = new() { DeadlineMs = 5000, MaxWorkUnits = 1000 } };
        cases["hydrate-response"] = new HydrateResponse { Matches = { new HydratedMatch { Status = ReadStatus.Found, Target = target, Path = "src/a.rs", Snippet = "hi", Language = "rust" } } };
        cases["tree-request"] = new ListTreeRequest { Build = Pin(), Directory = "src", PageSize = 20 };
        cases["tree-response"] = new ListTreeResponse { Status = ReadStatus.Found, Entries = { new TreeEntry { Path = "src/a.rs", SizeBytes = 5 } } };
        cases["missing-builds"] = new SearchResponse { MissingBuilds = new MissingSearchBuilds() };
        cases["file-build-reference"] = new ReadFileRequest { File = new() { Build = Pin(), Path = "src/界/a b.rs" }, MaxBytes = 128 };
        foreach (var length in new[] { 0, 15, 16, 17 })
        {
            var invalid = Pin(); invalid.Build.BuildId = ByteString.CopyFrom(new byte[length]);
            cases[$"invalid-build-uuid-{length}"] = invalid;
        }
        AddModuleRankingCases(cases);
        return cases;
    }

    /// <summary>The module ranking rounds and a search with a supplied ranking, which an empty list keeps present.</summary>
    private static void AddModuleRankingCases(Dictionary<string, IMessage> cases)
    {
        var scope = new ReadScope { TenantId = Uuid(Tenant), RepositoryIds = { ulong.MaxValue } };
        var budget = new ExecutionBudget { DeadlineMs = 5000, MaxWorkUnits = 1_000_000 };
        var query = new SearchAst { Text = new TextNode { Text = "retry budget" } };
        var summary = new ExecutionSummary { WorkUnits = 77 };
        var part = new ModuleStatisticsPart { Revision = 1, TermsDigest = ByteString.CopyFrom(Enumerable.Range(0, 32).Select(n => (byte)n).ToArray()),
            Modules = 1_204_311, FieldTokens = { 48_120_774, 9_310_552, 131_027_118, ulong.MaxValue },
            DocumentFrequencies = { 9_812, 1_377, 40_219, 2_904, 0, 12, 3, 0 },
            Names = { new RepositoryNameMatch { RepositoryId = ulong.MaxValue, Namespace = "acme/платформа", Leaf = true, Covered = 2 } } };
        SearchRequest Search(ModuleRanking ranking) => new() { Scope = scope, Query = query,
            Options = new() { PageSize = 20, SnippetBytes = 1024, MaxFileBytes = 1048576 }, Budget = budget, Builds = Pins(Pin()), ModuleRanking = ranking };
        cases["module-search-ranked"] = Search(new ModuleRanking { Modules = {
            new ModuleRank { RepositoryId = ulong.MaxValue, Directory = "src/界", Rank = 0 },
            new ModuleRank { RepositoryId = ulong.MaxValue, Directory = ".", Rank = 99 } } });
        cases["module-search-unranked"] = Search(new ModuleRanking());
        cases["module-search-page"] = new SearchPage { ResultType = SearchResultType.FileMatch, Execution = summary, ModuleRanking = ModuleRankingSource.Supplied };
        cases["module-statistics-request"] = new ModuleStatisticsRequest { Scope = scope, Query = query, Budget = budget, Builds = Pins(Pin()) };
        cases["module-statistics-response"] = new ModuleStatisticsResponse { Statistics = new ModuleStatisticsResult { Statistics = part, Execution = summary } };
        cases["module-statistics-missing-builds"] = new ModuleStatisticsResponse { MissingBuilds = new MissingSearchBuilds() };
        cases["module-rank-request"] = new RankModulesRequest { Scope = scope, Query = query, Budget = budget, Builds = Pins(Pin()), Statistics = { part, part } };
        // The engine's module order key of a module of repository ulong.MaxValue in "src/界" with score 0.75.
        var order = ByteString.CopyFrom(Convert.FromHexString("0740bfffffffffffffffffffff7372632fe7958c"));
        cases["module-rank-response"] = new RankModulesResponse { Candidates = new ModuleCandidates { Modules = { new RankedModule { Order = order } }, Execution = summary } };
        cases["module-rank-no-progress"] = new RankModulesResponse { NoProgress = new NoSearchProgress { Reason = PartialReason.WorkLimit, Execution = summary } };
    }
}

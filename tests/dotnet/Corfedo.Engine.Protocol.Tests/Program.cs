using Corfedo.Engine.Protocol.V1;
using Google.Protobuf;
using Google.Protobuf.Reflection;
using Grpc.Core;

if (args.Length == 2 && args[0] == "--rpc")
{
    await RpcChecks.Run(args[1]);
    return;
}
if (args.Length != 3) throw new ArgumentException("usage: consumer RUST_INPUT CSHARP_OUTPUT ECHO_OUTPUT");
var cases = WireCases.Create();
Directory.CreateDirectory(args[1]);
Directory.CreateDirectory(args[2]);
if (Directory.GetFiles(args[0], "*.bin").Length != cases.Count) throw new Exception("corpus count mismatch");
foreach (var (name, expected) in cases)
{
    var parsed = expected.Descriptor.Parser.ParseFrom(File.ReadAllBytes(Path.Combine(args[0], name + ".bin")));
    if (!expected.Equals(parsed)) throw new Exception($"Rust to C# mismatch: {name}");
    File.WriteAllBytes(Path.Combine(args[1], name + ".bin"), expected.ToByteArray());
    File.WriteAllBytes(Path.Combine(args[2], name + ".bin"), parsed.ToByteArray());
}
FileDescriptor[] descriptors = { CommonReflection.Descriptor, ContentReflection.Descriptor, QueryReflection.Descriptor,
    IndexingReflection.Descriptor, IndexerReflection.Descriptor, FleetReflection.Descriptor, NodeReflection.Descriptor };
if (descriptors.Any(d => d.Package != "corfedo.engine.v1")) throw new Exception("package mismatch");
var paths = descriptors.SelectMany(d => d.Services).SelectMany(s => s.Methods.Select(m => $"/{s.FullName}/{m.Name}")).ToHashSet();
if (paths.Count != 21) throw new Exception("service method count mismatch");
// Generated server bases compile without source projects or generation tools.
Type[] bases = { typeof(EngineContent.EngineContentBase), typeof(EngineQuery.EngineQueryBase),
    typeof(BuildCoordinator.BuildCoordinatorBase), typeof(EngineFleet.EngineFleetBase), typeof(EngineNodeLifecycle.EngineNodeLifecycleBase) };
if (bases.Length != descriptors.Sum(d => d.Services.Count)) throw new Exception("server surface mismatch");
var invoker = new RecordingInvoker();
new EngineQuery.EngineQueryClient(invoker).Search(new SearchRequest());
new EngineQuery.EngineQueryClient(invoker).Tally(new TallyRequest());
new EngineQuery.EngineQueryClient(invoker).ModuleStatistics(new ModuleStatisticsRequest());
new EngineQuery.EngineQueryClient(invoker).RankModules(new RankModulesRequest());
new EngineContent.EngineContentClient(invoker).ReadFile(new ReadFileRequest());
new EngineContent.EngineContentClient(invoker).ReadChunks(new ReadChunksRequest());
new BuildCoordinator.BuildCoordinatorClient(invoker).CompleteBuild(new CompleteBuildRequest());
using var watch = new EngineFleet.EngineFleetClient(invoker).WatchAssignments(new WatchAssignmentsRequest());
new EngineNodeLifecycle.EngineNodeLifecycleClient(invoker).Heartbeat(new HeartbeatRequest());
if (invoker.Paths.Count != 9 || invoker.Paths.Any(p => !paths.Contains(p))) throw new Exception("generated service path mismatch");
Console.WriteLine($"{cases.Count} wire cases verified in C#, 21 descriptor paths, 5 generated clients/server bases");

internal sealed class RecordingInvoker : CallInvoker
{
    public List<string> Paths { get; } = new();
    public override TResponse BlockingUnaryCall<TRequest, TResponse>(Method<TRequest,TResponse> method, string? host, CallOptions options, TRequest request)
    {
        Paths.Add(method.FullName);
        return Activator.CreateInstance<TResponse>();
    }
    public override AsyncServerStreamingCall<TResponse> AsyncServerStreamingCall<TRequest,TResponse>(Method<TRequest,TResponse> method, string? host, CallOptions options, TRequest request)
    {
        Paths.Add(method.FullName);
        return new(new EmptyStream<TResponse>(), Task.FromResult(new Metadata()), () => Status.DefaultSuccess, () => new Metadata(), () => {});
    }
    public override AsyncUnaryCall<TResponse> AsyncUnaryCall<TRequest,TResponse>(Method<TRequest,TResponse> method, string? host, CallOptions options, TRequest request) => throw new NotSupportedException();
    public override AsyncClientStreamingCall<TRequest,TResponse> AsyncClientStreamingCall<TRequest,TResponse>(Method<TRequest,TResponse> method, string? host, CallOptions options) => throw new NotSupportedException();
    public override AsyncDuplexStreamingCall<TRequest,TResponse> AsyncDuplexStreamingCall<TRequest,TResponse>(Method<TRequest,TResponse> method, string? host, CallOptions options) => throw new NotSupportedException();
    private sealed class EmptyStream<T> : IAsyncStreamReader<T>
    {
        public T Current => default!;
        public Task<bool> MoveNext(CancellationToken cancellationToken) => Task.FromResult(false);
    }
}

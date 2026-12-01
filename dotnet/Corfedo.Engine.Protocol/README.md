# Corfedo.Engine.Protocol

The internal gRPC contract between Corfedo Platform and the Corfedo Search engine: protobuf DTOs and gRPC
clients and server bases in `Corfedo.Engine.Protocol.V1`, for .NET Standard 2.0.

It is not a public API. To call Corfedo from your own code, use the
[.NET SDK](https://github.com/corfedo/corfedo-dotnet-sdk) or the [HTTP API](https://docs.corfedo.ai/connect/api/).

Each package version matches the Corfedo Search release with the same number.

## License

This internal engine package is Fair Source under FSL-1.1-ALv2, including its
engine contracts and generated bindings. The package includes `LICENSE.md`
and `NOTICE`. Internal commercial use is permitted; Competing Use is restricted
as defined in the license. Each version becomes available under Apache-2.0
two years after it is made available.

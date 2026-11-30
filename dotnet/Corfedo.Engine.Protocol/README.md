# Corfedo.Engine.Protocol

Internal infrastructure contracts between Corfedo Platform and Corfedo Search.
The package provides protobuf DTOs and gRPC clients/server bases in
`Corfedo.Engine.Protocol.V1`. It targets .NET Standard 2.0.

Platform uses a pinned `PackageReference`. Its adapters map these DTOs to the
platform's own operation contracts. Engine DTOs are not public API or SDK
models. SDKs and the public CLI consume the platform public API only.

The package version equals the search workspace release version. Protocol
sources and generation tooling are not required by consumers.

## License

This internal engine package is Fair Source under FSL-1.1-ALv2, including its
engine contracts and generated bindings. The package includes `LICENSE.md`
and `NOTICE`. Internal commercial use is permitted; Competing Use is restricted
as defined in the license. Each version becomes available under Apache-2.0
two years after it is made available.

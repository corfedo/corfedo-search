# C# identifier oracle

`csharp-identifiers.roslyn.json` contains the compiler declaration tuples for
`csharp-identifiers.cs`, generated with .NET SDK 10.0.300 and a Roslyn program
that lists the declarations of a source file. The fixture covers verbatim names,
Unicode escapes, escaped and literal formatting characters, non-ASCII names,
source geometry, constructors, fields/events, enum members and namespace trivia.
Composed and decomposed accent spellings remain distinct, matching the compiler's
token values.

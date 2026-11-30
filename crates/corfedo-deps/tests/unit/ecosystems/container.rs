use super::*;
use crate::payload::{Gap, GapKind};

#[test]
fn test_dockerfile_basic() {
    let content = r#"FROM mcr.microsoft.com/dotnet/sdk:8.0 AS build
WORKDIR /src
COPY . .
RUN dotnet build

FROM mcr.microsoft.com/dotnet/aspnet:8.0
COPY --from=build /app .
"#;
    let parser = ContainerParser;
    let edges = parser.parse_manifest("Dockerfile", content).unwrap();
    assert_eq!(edges.len(), 2);

    assert_eq!(edges[0].to.name, "mcr.microsoft.com/dotnet/sdk");
    assert_eq!(edges[0].to.version, "8.0");
    assert_eq!(edges[0].dep_kind, DepKind::Runtime);
    assert_eq!(edges[0].to.ecosystem, Ecosystem::Docker);
    assert_eq!(edges[0].resolution_kind, ResolutionKind::Declared);

    assert_eq!(edges[1].to.name, "mcr.microsoft.com/dotnet/aspnet");
    assert_eq!(edges[1].to.version, "8.0");
}

#[test]
fn test_dockerfile_scratch() {
    let content = "FROM scratch\nCOPY binary /\n";
    let parser = ContainerParser;
    let edges = parser.parse_manifest("Dockerfile", content).unwrap();
    assert!(edges.is_empty());
}

#[test]
fn test_dockerfile_no_tag() {
    let content = "FROM ubuntu\nRUN apt-get update\n";
    let parser = ContainerParser;
    let edges = parser.parse_manifest("Dockerfile", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "ubuntu");
    assert_eq!(edges[0].to.version, "");
    assert_eq!(edges[0].resolution_kind, ResolutionKind::Declared);
}

#[test]
fn test_dockerfile_tag_and_digest() {
    let parser = ContainerParser;
    let edges = parser
        .parse_manifest("Dockerfile", "FROM nginx:1.25@sha256:abc\n")
        .unwrap();
    assert_eq!(
        (edges[0].to.name.as_str(), edges[0].to.version.as_str()),
        ("nginx", "1.25")
    );
    assert_eq!(edges[0].provenance.reference.as_deref(), Some("sha256:abc"));
}

#[test]
fn test_dockerfile_digest_pinned() {
    let content =
        "FROM nginx@sha256:abc123def456789012345678901234567890abcdef1234567890abcdef12\n";
    let parser = ContainerParser;
    let edges = parser.parse_manifest("Dockerfile", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "nginx");
    assert_eq!(edges[0].to.version, "");
    let p = &edges[0].provenance;
    assert_eq!(
        (p.reference_kind, p.reference.as_deref()),
        (
            Some(ReferenceKind::Digest),
            Some("sha256:abc123def456789012345678901234567890abcdef1234567890abcdef12")
        )
    );
}

#[test]
fn test_dockerfile_multi_stage() {
    let content = r#"FROM node:20-alpine AS deps
RUN npm install

FROM node:20-alpine AS builder
COPY --from=deps /app/node_modules ./node_modules
RUN npm run build

FROM node:20-alpine AS runner
COPY --from=builder /app/.next ./.next
"#;
    let parser = ContainerParser;
    let edges = parser.parse_manifest("Dockerfile", content).unwrap();
    assert_eq!(edges.len(), 3);
    assert!(edges.iter().all(|e| e.to.name == "node"));
    assert!(edges.iter().all(|e| e.to.version == "20-alpine"));
}

#[test]
fn stages_name_their_context_by_alias_else_index_when_the_file_has_several() {
    let content = "FROM node:20 AS Deps\nFROM deps\nFROM alpine:3\n";
    let edges = ContainerParser
        .parse_manifest("Dockerfile", content)
        .unwrap();
    let contexts: Vec<_> = edges
        .iter()
        .map(|e| (e.to.name.as_str(), e.context.as_deref()))
        .collect();
    assert_eq!(contexts, [("node", Some("Deps")), ("alpine", Some("2"))]);

    let single = ContainerParser
        .parse_manifest("Dockerfile", "FROM node:20 AS build\n")
        .unwrap();
    assert_eq!(single[0].context, None);
}

#[test]
fn test_dockerfile_arg_default_is_supplied() {
    let content = r#"ARG VERSION=latest
ARG BASE=debian:12
FROM myimage:${VERSION}
FROM node:${VERSION}-alpine
FROM ${BASE}
"#;
    let evidence = ContainerParser
        .parse_manifest_in("app/Dockerfile", content, &crate::Isolated)
        .unwrap();
    let rows: Vec<_> = evidence
        .requirements
        .iter()
        .map(|r| {
            (
                r.name.as_str(),
                r.constraint.as_str(),
                r.reference_kind,
                r.supplied.clone(),
            )
        })
        .collect();
    let supplied = |value: &str, property: &str| {
        Some(Supplied {
            value: value.into(),
            path: "app/Dockerfile".into(),
            property: Some(property.into()),
        })
    };
    assert_eq!(
        rows,
        vec![
            (
                "myimage",
                "${VERSION}",
                Some(ReferenceKind::Symbolic),
                supplied("latest", "VERSION")
            ),
            (
                "node",
                "${VERSION}-alpine",
                Some(ReferenceKind::Symbolic),
                supplied("latest-alpine", "VERSION")
            ),
            (
                "debian",
                "${BASE}",
                Some(ReferenceKind::Symbolic),
                supplied("12", "BASE")
            ),
        ]
    );
}

#[test]
fn test_dockerfile_platform() {
    let content = "FROM --platform=linux/amd64 golang:1.21\n";
    let parser = ContainerParser;
    let edges = parser.parse_manifest("Dockerfile", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "golang");
    assert_eq!(edges[0].to.version, "1.21");
}

#[test]
fn test_containerfile() {
    let content = "FROM registry.access.redhat.com/ubi9/ubi-minimal:9.3\nRUN microdnf install\n";
    let parser = ContainerParser;
    let edges = parser.parse_manifest("Containerfile", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(
        edges[0].to.name,
        "registry.access.redhat.com/ubi9/ubi-minimal"
    );
    assert_eq!(edges[0].to.version, "9.3");
}

#[test]
fn test_parse_lock_returns_none() {
    let parser = ContainerParser;
    let result = parser.parse_lock("Dockerfile", "").unwrap();
    assert!(result.is_none());
}

#[test]
fn test_published_packages_empty() {
    let parser = ContainerParser;
    let pkgs = parser.published_packages("Dockerfile", "FROM ubuntu:22.04");
    assert!(pkgs.is_empty());
}

#[test]
fn test_all_edges_tagged_docker() {
    let content = "FROM node:20\nFROM python:3.12\n";
    let parser = ContainerParser;
    let edges = parser.parse_manifest("Dockerfile", content).unwrap();
    assert!(edges.iter().all(|e| e.to.ecosystem == Ecosystem::Docker));
    assert!(edges.iter().all(|e| e.from.ecosystem == Ecosystem::Docker));
}

#[test]
fn test_case_insensitive_from() {
    let content = "from ubuntu:22.04\n";
    let parser = ContainerParser;
    let edges = parser.parse_manifest("Dockerfile", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "ubuntu");
}

#[test]
fn test_dockerfile_arg_without_default_is_unresolved() {
    let content = r#"ARG BASEIMAGE
ARG GO_VERSION
ARG IMAGE=$REGISTRY/app
FROM ${BASEIMAGE} AS base
FROM golang:$GO_VERSION
FROM ${IMAGE}
FROM base
FROM alpine:3.20
"#;
    let evidence = ContainerParser
        .parse_manifest_in("Dockerfile", content, &crate::Isolated)
        .unwrap();
    let rows: Vec<_> = evidence
        .requirements
        .iter()
        .map(|r| {
            (
                r.name.as_str(),
                r.constraint.as_str(),
                r.reference_kind,
                r.gap.clone(),
            )
        })
        .collect();
    let unresolved = |name: &str| Some(Gap::about(GapKind::UnresolvedProperty, name));
    assert_eq!(
        rows,
        vec![
            ("${BASEIMAGE}", "", None, unresolved("BASEIMAGE")),
            ("golang", "$GO_VERSION", None, unresolved("GO_VERSION")),
            ("$REGISTRY/app", "", None, unresolved("REGISTRY")),
            ("alpine", "3.20", Some(ReferenceKind::Symbolic), None),
        ]
    );
}

#[test]
fn test_dockerfile_unclosed_argument_fails() {
    let parser = ContainerParser;
    assert!(matches!(
        parser.parse_manifest("Dockerfile", "FROM ${BASEIMAGE\n"),
        Err(DepParseError::ParseFailure { .. })
    ));
}

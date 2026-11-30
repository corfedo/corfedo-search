ARG NODE=20
FROM node:${NODE}-alpine AS build
FROM gcr.io/distroless/nodejs20@sha256:abc
FROM registry.example.org:5000/team/app:1.4@sha256:0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0
FROM ubuntu

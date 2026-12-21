# syntax=docker/dockerfile:1
# Build on the target architecture. Only the checked helper tree is exported.
FROM golang:1.25.1-alpine3.22@sha256:b6ed3fd0452c0e9bcdef5597f29cc1418f61672e9d3a2f55bf02e7222c014abd AS build
RUN apk add --no-cache build-base cmake ninja pkgconf python3 perl linux-headers \
    patchelf curl tar ca-certificates perl-utils
WORKDIR /source
COPY scripts/ scripts/
COPY crates/ashell-rdp/ crates/ashell-rdp/
RUN python3 scripts/rdp-build.py helper --work /build --stage /out
FROM scratch
COPY --from=build /out/ /

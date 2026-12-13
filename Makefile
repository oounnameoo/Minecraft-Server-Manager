.PHONY: dev build build-cli docker-buildx test lint test-web verify

BUILD_COMMIT := $(shell git rev-parse HEAD 2>/dev/null || echo unknown)
BUILD_DIRTY := $(shell test -z "$$(git status --porcelain 2>/dev/null)" && echo false || echo true)
BUILD_TIME := $(shell date -u +%Y-%m-%dT%H:%M:%SZ)
PLATFORMS ?= linux/amd64,linux/arm64
IMAGE_TAG ?= mcm:latest

# Build the Rust backend and CLI, embedding the frontend build.
build:
	cd web && pnpm build
	cd rust && \
		MCM_BUILD_COMMIT=$(BUILD_COMMIT) \
		MCM_BUILD_DIRTY=$(BUILD_DIRTY) \
		MCM_BUILD_TIME=$(BUILD_TIME) \
		cargo build --release --workspace
	cp rust/target/release/mcm ./mcm
	cp rust/target/release/mcm-cli ./mcm-cli

build-cli:
	cd rust && \
		MCM_BUILD_COMMIT=$(BUILD_COMMIT) \
		MCM_BUILD_DIRTY=$(BUILD_DIRTY) \
		MCM_BUILD_TIME=$(BUILD_TIME) \
		cargo build --release -p mcm-cli
	cp rust/target/release/mcm-cli ./mcm-cli

# Build a multi-architecture Docker image (linux/amd64 and linux/arm64) with Docker Buildx.
# Pass PUSH=true IMAGE_TAG=ghcr.io/<owner>/minecraft-server-manager:latest to push.
docker-buildx:
	docker buildx build --platform $(PLATFORMS) -t $(IMAGE_TAG) $(if $(filter true 1 yes,$(PUSH)),--push,) .

dev:
	cd rust && cargo run -p mcm-server

test:
	cd rust && cargo test --workspace

lint:
	cd rust && cargo clippy --workspace --all-targets

test-web:
	cd web && pnpm typecheck && pnpm lint && pnpm test && pnpm build

verify: build test test-web

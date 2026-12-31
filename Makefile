.PHONY: test build fmt lint image up down logs dashboard acceptance clean

IMAGE ?= zerg-kali:latest

test:
	cargo test --workspace

build:
	cargo build --release -p rpi-orchestrator -p rpi-goal

fmt:
	cargo fmt --all

lint:
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets -- -D warnings

image:
	docker build -f deploy/Dockerfile -t $(IMAGE) .

up:
	docker compose -f deploy/docker-compose.yml up -d

down:
	docker compose -f deploy/docker-compose.yml down

logs:
	docker compose -f deploy/docker-compose.yml logs -f

# 实时工作轨迹看板（默认 http://127.0.0.1:8900，读取容器内最新 rpi 会话）
dashboard:
	python dashboard/server.py

acceptance:
	bash scripts/acceptance.sh

clean:
	cargo clean

# syntax=docker/dockerfile:1.7

FROM node:22-bookworm-slim AS frontend-builder
WORKDIR /app/frontend

COPY frontend/package.json frontend/yarn.lock frontend/.yarnrc.yml frontend/.pnp.cjs frontend/.pnp.loader.mjs ./
COPY frontend/.yarn ./.yarn

RUN corepack enable \
  && yarn install --immutable

COPY frontend ./
RUN yarn build

FROM rust:1-bookworm AS backend-builder
WORKDIR /app/backend

COPY backend/Cargo.toml backend/Cargo.lock ./
COPY backend/src ./src
COPY --from=frontend-builder /app/frontend/dist /app/frontend/dist

RUN cargo build --release --locked --features embed-frontend

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
  && apt-get install -y --no-install-recommends \
    ca-certificates \
    iputils-ping \
    python3 \
    python3-pip \
    python3-venv \
  && rm -rf /var/lib/apt/lists/*

WORKDIR /app

COPY --from=backend-builder /app/backend/target/release/esphome-ui-backend /usr/local/bin/esphome-ui-backend

ENV ESPHOME_UI_HOST=0.0.0.0
ENV ESPHOME_UI_PORT=80
ENV ESPHOME_UI_CONFIG_DIR=/config

EXPOSE 80
VOLUME ["/config"]

ENTRYPOINT ["/usr/local/bin/esphome-ui-backend"]

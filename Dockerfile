# The frontend is the same on every platform, so it is built once, on the build machine.
FROM --platform=$BUILDPLATFORM node:26.10.0-bookworm-slim@sha256:3ffc19ea878019d9e9ae8971732ad4a03cda44f167107173174b60ed7c65bed3 AS frontend
WORKDIR /src
RUN npm install --global pnpm@10.28.0
COPY package.json pnpm-lock.yaml ./
RUN pnpm install --frozen-lockfile
COPY vite.config.ts tsconfig.json ./
COPY resources/ ./resources/
# The build also writes the view that sets the saved color scheme before the page shows.
RUN pnpm build && test -s public/build/manifest.json && test -s resources/views/preferences.html

FROM rust:1.100.0-bookworm@sha256:75d26c23c24cc6ea1cdabf0714a6bff8fd7bf3248716043fd7ae86dac7f41b94 AS build
WORKDIR /src
# The dependencies first, against an empty app, so a change to the app does not rebuild them.
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src \
    && echo 'fn main() {}' > src/main.rs \
    && touch src/lib.rs \
    && cargo build --release --locked \
    && rm -rf src
COPY src/ ./src/
RUN touch src/main.rs src/lib.rs && cargo build --release --locked
RUN mkdir -p /out/app/resources && cp target/release/notebook /out/app/notebook
COPY --from=frontend /src/resources/views/ /out/app/resources/views/
COPY --from=frontend /src/public/ /out/app/public/

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd
COPY --from=build /out/app/ /app/
ARG VCS_REF
LABEL org.opencontainers.image.source="https://github.com/danielfrg/notebook" \
      org.opencontainers.image.revision=$VCS_REF \
      org.opencontainers.image.licenses="Apache-2.0"
# The app keeps nothing of its own: no session, cache, queue or database. Its only state is the
# vaults, which are mounted and named by NOTEBOOK_VAULTS.
ENV APP_ENV=production \
    APP_DEBUG=false \
    LOG_CHANNEL=stderr \
    SERVER_HOST=0.0.0.0 \
    SERVER_PORT=8080 \
    SESSION_DRIVER=cookie \
    CACHE_STORE=memory \
    QUEUE_CONNECTION=sync
WORKDIR /app
EXPOSE 8080
USER 65532:65532
ENTRYPOINT ["/app/notebook"]

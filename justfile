set dotenv-load := true

default:
    @just --list

# Install the frontend dependencies
install:
    pnpm install --frozen-lockfile

# App server and Vite dev server, restarting on changes
dev:
    pnpm dev

# Format the Rust and frontend code
fmt:
    cargo fmt
    pnpm check:fix

# Everything: format, lint, tests and type checks
check:
    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test
    pnpm check
    pnpm types:check
    pnpm test

# Build the frontend assets and the release binary
build: install
    pnpm build
    cargo build --release

# Build the container image
image:
    docker build -t notebook:local --build-arg VCS_REF=$(git rev-parse HEAD) .

# Run the image the way it is deployed and check it end to end
smoke: image
    bash scripts/container-smoke.sh notebook:local

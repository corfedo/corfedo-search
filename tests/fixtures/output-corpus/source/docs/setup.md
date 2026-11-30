# Setup

1. Install Rust, Node.js 22, Python 3.12, .NET 10 and Go 1.24.
2. Run `cargo build` in the repository root and `npm ci` in `web/`.
3. Start the database and set `DATABASE_URL`.

The staging database was once configured as `postgres://orders:s3cr3t-pass@staging-db:5432/orders`; rotate that
password before using the staging environment.

# Orders

Orders accepts, prices and ships customer orders. The Rust core prices an order, the web client shows it, the
Python service sends notifications, the C# API serves partners and the Go tool imports old orders.

## Configuration

The service reads its database from `DATABASE_URL`, for example
`postgres://orders:${DB_PASSWORD}@db.internal:5432/orders`. Example values in this file are not credentials:
`api_key = "example-key-not-real"` and `token: replace-me`.

See [the setup guide](docs/setup.md).

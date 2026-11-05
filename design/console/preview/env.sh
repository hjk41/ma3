# Local preview server for UI review (selfhost mode, isolated database ma3preview, port 8090).
export CARGO_HOME=/Users/hct/ma3/.tools/cargo RUSTUP_HOME=/Users/hct/ma3/.tools/rustup PATH=/Users/hct/ma3/.tools/cargo/bin:$PATH
export SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX15.4.sdk
export MA3_MODE=selfhost MA3_COMMONS_ENABLED=true MA3_BIND=127.0.0.1:8090 MA3_PUBLIC_BASE_URL=http://127.0.0.1:8090
export MA3_DATABASE_URL='postgres://ma3:ma3dev@127.0.0.1:15434/ma3preview'
export MA3_SECRET_KEY=0000000000000000000000000000000000000000000000000000000000000001
export SQLX_OFFLINE=true

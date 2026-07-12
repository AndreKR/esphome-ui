# ESPHome UI

![Screenshot](docs/screenshot.png)

An alternative, file-centric UI for ESPHome.

This provides an interface to manage files in your config directory and install and call the ESPHome CLI.

### Differences from ESPHome Device Builder

Unlike ESPHome Device Builder, this UI is focused on file editing, both for device YAMLs and also for `!include`
files/packages and local components.

It does not have the visual editor that Device Builder has. It also currently does not support uploading over a serial
port of the server.

It does have the ability to "publish" firmware, i.e. to call a script after building that can for example upload the
firmware to a web server and trigger an OTA update over HTTP.

## Usage

### Docker

```shell
docker run \
  -p 6053:80 \
  -v ./config:/config \
  ghcr.io/andrekr/esphome-ui:latest
```

Or with host networking:

```shell
docker run \
  --network=host \
  -e ESPHOME_UI_PORT=6053 \
  -v ./config:/config \
  ghcr.io/andrekr/esphome-ui:latest
```

### Local

Just download and run:

```shell
./esphome-ui-windows-x86_64.exe
```

The default ESPHome config dir is `./config` (relative to the cwd), override with `ESPHOME_UI_CONFIG_DIR`.

## Development

Prerequisites: Node.js + Yarn for the frontend, Rust for the backend.

#### To build the frontend:

```shell
cd frontend
yarn install
yarn build
```

#### To run the frontend dev server:

```shell
cd frontend
yarn dev
```

The backend URL defaults to `http://127.0.0.1:6053`, override with `ESPHOME_UI_BACKEND_URL`.

#### To run the backend:

```shell
cd backend
cargo run
```

#### Have the backend serve the frontend:

```shell
cd backend
cargo run -- --frontend-dist ../frontend/dist
```

#### Build the backend with embedded frontend:

```shell
cd backend
cargo build --features embed-frontend
```

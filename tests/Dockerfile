FROM rust:1-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends dosfstools mtools fdisk \
    gcc-mingw-w64-x86-64 xvfb imagemagick xdotool libgl1-mesa-dri libgl1 libegl1 libxkbcommon-x11-0 \
    libx11-xcb1 libxcursor1 libxi6 libxrandr2 fonts-dejavu-core && rm -rf /var/lib/apt/lists/*
RUN rustup target add x86_64-pc-windows-gnu && rustup component add clippy rustfmt
RUN apt-get update && apt-get install -y --no-install-recommends nsis p7zip-full && rm -rf /var/lib/apt/lists/*
WORKDIR /app

# Ambiente de build do .deb: Ubuntu 24.04, a base mais antiga entre os alvos
# (Mint 22 usa a mesma; Debian 13, testing e Ubuntu 26.04 são mais novos).
FROM ubuntu:24.04

ARG PACOTES
ARG UBUNTU_MIRROR
ENV DEBIAN_FRONTEND=noninteractive
RUN if [ -n "$UBUNTU_MIRROR" ]; then \
      sed -Ei "s#http://(archive|security)\.ubuntu\.com/ubuntu/?#$UBUNTU_MIRROR#g" \
        /etc/apt/sources.list.d/ubuntu.sources; \
    fi \
    && apt-get update -o APT::Update::Error-Mode=any \
    && apt-get install -y --no-install-recommends \
        build-essential ca-certificates curl dpkg-dev pkg-config $PACOTES \
    && rm -rf /var/lib/apt/lists/*

# O rustc do 24.04 é antigo demais: Rust estável pelo rustup, em /opt.
ENV RUSTUP_HOME=/opt/rustup PATH=/opt/cargo/bin:$PATH
RUN curl -fsSL --proto =https https://sh.rustup.rs \
      | CARGO_HOME=/opt/cargo sh -s -- -y --profile minimal \
    && chmod -R a+rX /opt/rustup /opt/cargo

# Pastas dos volumes, graváveis pelo usuário que roda o build.
RUN mkdir -p /alvo /cargo && chmod 777 /alvo /cargo
ENV CARGO_HOME=/cargo CARGO_TARGET_DIR=/alvo
WORKDIR /projeto

# Build and check environment (TC-9, docs/plan.md §8): a workstation needs only Docker.
#
# Every input is pinned: the base image by digest, apt by a dated snapshot, rustup and the
# prebuilt check tools by sha256. These pins were verified by Jackstay (base, snapshot, rustup)
# and Galley (tools) on the same host. ./dev tags the image by a hash of this file and
# rust-toolchain.toml.
FROM ubuntu:26.04@sha256:c098726dd9b9733f3e885f8de0ef375206a311b0a317eadc40d347b1115fb944

ARG APT_SNAPSHOT=20261020T000000Z
ARG RUSTUP_VERSION=1.29.2
ARG RUSTUP_SHA256=5be191e8c70a5007074254cb74d78dbfdd25cd5a61c27de7b8e5410122ec24f4

# The snapshot service is HTTPS-only and the base image has no CA certificates, so those come
# from the live archive first. --error-on=any: apt-get update otherwise exits 0 on a failed index.
# - build: build-essential pkg-config curl git jq
# - gate: shellcheck
# - the X tests (M1b): xvfb xauth x11-utils x11-xserver-utils xdotool, and xfwm4 for the real
#   window manager under Xvfb
# - independent reference renders (plan §9): imagemagick python3-pil librsvg2-bin
RUN apt-get update --error-on=any \
 && apt-get install -y --no-install-recommends ca-certificates \
 && apt-get update --error-on=any --snapshot "${APT_SNAPSHOT}" \
 && apt-get install -y --no-install-recommends --snapshot "${APT_SNAPSHOT}" \
      build-essential pkg-config curl git jq shellcheck \
      xvfb xauth x11-utils x11-xserver-utils xdotool xfwm4 \
      imagemagick python3-pil librsvg2-bin desktop-file-utils xclip \
 && rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
COPY rust-toolchain.toml /tmp/toolchain/rust-toolchain.toml
RUN curl -fsSL -o /tmp/rustup-init \
      "https://static.rust-lang.org/rustup/archive/${RUSTUP_VERSION}/x86_64-unknown-linux-gnu/rustup-init" \
 && echo "${RUSTUP_SHA256}  /tmp/rustup-init" | sha256sum -c - \
 && chmod +x /tmp/rustup-init \
 && /tmp/rustup-init -y --no-modify-path --profile minimal --default-toolchain none \
 && cd /tmp/toolchain && rustup toolchain install \
 && rustup default "$(rustup show active-toolchain | cut -d' ' -f1)" && rustup show active-toolchain \
 && rm -rf /tmp/rustup-init /tmp/toolchain \
 && chmod -R a+rX /opt/rustup /opt/cargo

# Prebuilt check tools, pinned by sha256: a Substitute for `cargo install`, minutes faster.
RUN cd /tmp \
 && curl -fsSL -o deny.tgz https://github.com/EmbarkStudios/cargo-deny/releases/download/0.20.2/cargo-deny-0.20.2-x86_64-unknown-linux-musl.tar.gz \
 && echo "9f12ed4c49936e09b48bf862b595cde2fe64fcbd9d74dfacac6131ca824c8d5f  deny.tgz" | sha256sum -c - \
 && tar xzf deny.tgz --strip-components=1 -C /usr/local/bin cargo-deny-0.20.2-x86_64-unknown-linux-musl/cargo-deny \
 && curl -fsSL -o nextest.tgz https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-0.9.146/cargo-nextest-0.9.146-x86_64-unknown-linux-gnu.tar.gz \
 && echo "682c21b777c333e96fd532e114d3a5a894e0729ab88d94c0a9f20f8419695428  nextest.tgz" | sha256sum -c - \
 && tar xzf nextest.tgz -C /usr/local/bin cargo-nextest \
 && curl -fsSL -o mutants.tgz https://github.com/sourcefrog/cargo-mutants/releases/download/v27.1.0/cargo-mutants-x86_64-unknown-linux-gnu.tar.gz \
 && echo "dfe6dc37d0342c891d2829b5a695aa57c2d0edecef7e7d0399a30cc6e206411e  mutants.tgz" | sha256sum -c - \
 && tar xzf mutants.tgz -C /usr/local/bin cargo-mutants \
 && rm -f deny.tgz nextest.tgz mutants.tgz \
 && cargo deny --version && cargo nextest --version && cargo mutants --version

# Fuzzing (plan §9, TS-16): cargo-fuzz built at an exact version with its own lockfile, and one
# pinned nightly used only by it (libFuzzer needs -Z flags). The pins are Jackstay's, verified on
# this host's image.
ARG FUZZ_NIGHTLY=nightly-2026-10-15
RUN cargo install --locked --root /opt/cargo cargo-fuzz@0.13.2 \
 && rustup toolchain install "${FUZZ_NIGHTLY}" --profile minimal \
 && rm -rf /opt/cargo/registry /opt/cargo/git \
 && chmod -R a+rX /opt/rustup /opt/cargo \
 && cargo fuzz --version
ENV FUZZ_NIGHTLY=${FUZZ_NIGHTLY}

# prove-checks, panic-sites and rust-checks, from the standard's own tools at a reviewed commit
# (TC-3, AD-7): review what changed before moving the hash, in docs/tool-reviews.md (a gate step).
ARG STANDARD_TOOLS=2f925ff0997968fb251b430bdbba0f41ed371e76
RUN cargo install --locked --root /usr/local \
      --git https://github.com/odclcslkrpb5k/paranoid-typescript --rev "${STANDARD_TOOLS}" \
      prove-checks panic-sites rust-checks \
 && rm -rf /opt/cargo/registry /opt/cargo/git

# avifenc, for the AVIF fixtures (tools/gen-fixtures): no other tool here writes AVIF. A layer of
# its own, last, so that adding it built nothing again; from the same dated snapshot.
RUN apt-get update --error-on=any --snapshot "${APT_SNAPSHOT}" \
 && apt-get install -y --no-install-recommends --snapshot "${APT_SNAPSHOT}" libavif-bin \
 && rm -rf /var/lib/apt/lists/*

# cjxl and djxl, for the JPEG XL fixtures (tools/gen-fixtures), as avifenc.
RUN apt-get update --error-on=any --snapshot "${APT_SNAPSHOT}" \
 && apt-get install -y --no-install-recommends --snapshot "${APT_SNAPSHOT}" libjxl-tools \
 && rm -rf /var/lib/apt/lists/*

# heif-enc and heif-dec, for the HEIC fixtures (tools/gen-fixtures), as avifenc; with x265 (GPL) and
# libde265 (LGPL), which run here and are neither copied nor linked into anything of ours.
RUN apt-get update --error-on=any --snapshot "${APT_SNAPSHOT}" \
 && apt-get install -y --no-install-recommends --snapshot "${APT_SNAPSHOT}" \
      libheif-examples libheif-plugin-x265 libheif-plugin-libde265 \
 && rm -rf /var/lib/apt/lists/*

# rustup's default above is the pinned toolchain, so tools run outside /work (cargo deny's
# version check here) find it too; inside /work, rust-toolchain.toml selects the same one.
# Per-run caches live in the bind-mounted tree (gitignored), so the container runs as the host
# user and nothing is shared between copies of the tree (TS-8).
ENV CARTOUCHE_DEV_CONTAINER=1 CARGO_HOME=/work/.cache/cargo
WORKDIR /work

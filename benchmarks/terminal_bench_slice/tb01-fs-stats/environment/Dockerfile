FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

RUN apt-get update \
    && apt-get install -y --no-install-recommends python3-minimal \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /workspace
RUN mkdir -p /workspace/fixture_tree/alpha /workspace/fixture_tree/beta/nested \
    && printf 'alpha-one\n' > /workspace/fixture_tree/root.txt \
    && printf '1234567890' > /workspace/fixture_tree/alpha/a1.dat \
    && printf 'hello world!\n' > /workspace/fixture_tree/alpha/a2.dat \
    && printf 'beta-item' > /workspace/fixture_tree/beta/b1.bin \
    && printf 'deep-record-42\n' > /workspace/fixture_tree/beta/nested/n1.txt \
    && ln -s /workspace/fixture_tree/root.txt /workspace/fixture_tree/link_root.txt

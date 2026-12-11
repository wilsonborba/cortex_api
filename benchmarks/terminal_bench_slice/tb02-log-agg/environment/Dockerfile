FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

RUN apt-get update \
    && apt-get install -y --no-install-recommends python3-minimal \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /workspace
RUN mkdir -p /workspace/logs \
    && printf '{"endpoint":"/health","status":200}\n{"endpoint":"/chats","status":503}\n{"endpoint":"/chats","status":503}\n{"endpoint":"/files","status":500}\n' > /workspace/logs/api-a.log \
    && printf '{"endpoint":"/chats","status":200}\n{"endpoint":"/chats","status":500}\n{"endpoint":"/health","status":200}\n{"endpoint":"/files","status":404}\n' > /workspace/logs/api-b.log

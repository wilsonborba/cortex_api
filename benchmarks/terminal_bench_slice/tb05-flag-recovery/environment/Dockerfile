FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

RUN apt-get update \
    && apt-get install -y --no-install-recommends python3-minimal \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /workspace
RUN cat <<'DATA' > /workspace/records.dat
# ID|ENV|SCORE
svc-zulu|prod|85
svc-alpha|staging|95
svc-bravo|prod|50
svc-charlie|prod|not_a_number
svc-alpha|prod|62
svc-zulu|prod|99
svc-delta|prod|49
malformed_row

svc-echo|prod|71
DATA

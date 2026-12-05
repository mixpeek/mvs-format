# PostgreSQL that reads MVS namespaces in place. Build from the repository root:
#   docker build -f sql/postgres/Dockerfile -t mvs-postgres .
#   docker run -e POSTGRES_PASSWORD=... -e MVS_ROOT=/data -v ./plane:/data:ro -p 5432:5432 mvs-postgres
# See docs/sql/postgres.md.
FROM postgres:17
RUN apt-get update \
 && apt-get install -y --no-install-recommends postgresql-plpython3-17 postgresql-17-pgvector python3-pip \
 && rm -rf /var/lib/apt/lists/*
COPY python /opt/mvs-python
RUN pip3 install --break-system-packages --no-cache-dir "/opt/mvs-python[postgres,cloud]"
COPY sql/postgres/initdb.sh /docker-entrypoint-initdb.d/50-mvs.sh

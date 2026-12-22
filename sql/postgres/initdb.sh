#!/bin/bash
# Runs once, when the image initializes its database. Installs PL/Python, pgvector and the mvs schema, attaches each
# namespace named in MVS_NAMESPACES (or every namespace under MVS_ROOT), and makes a read-only role when
# MVS_READER_PASSWORD is set.
set -euo pipefail
psql=(psql -v ON_ERROR_STOP=1 --username "$POSTGRES_USER" --dbname "$POSTGRES_DB")
"${psql[@]}" <<'SQL'
CREATE EXTENSION IF NOT EXISTS plpython3u;
CREATE EXTENSION IF NOT EXISTS vector;
DO $$ import mvs_format.postgres; mvs_format.postgres.install(plpy) $$ LANGUAGE plpython3u;
SQL
if [ -n "${MVS_ROOT:-}" ]; then
  "${psql[@]}" -v root="$MVS_ROOT" -v names="${MVS_NAMESPACES:-}" <<'SQL'
SELECT count(*) AS statements FROM (
  SELECT mvs.attach(:'root', ns, NULL)
  FROM unnest(CASE WHEN :'names' = '' THEN mvs.namespaces(:'root') ELSE string_to_array(:'names', ',') END) AS ns
) s;
SQL
fi
if [ -n "${MIXPEEK_API:-}" ] && [ -n "${MIXPEEK_NAMESPACES:-}" ]; then
  # Mixpeek namespaces, read through the API's SQL endpoint with MIXPEEK_API_KEY from this server's environment
  "${psql[@]}" -v api="$MIXPEEK_API" -v names="$MIXPEEK_NAMESPACES" <<'SQL'
SELECT count(*) AS statements FROM (
  SELECT mvs.attach_mixpeek(:'api', ns, NULL) FROM unnest(string_to_array(:'names', ',')) AS ns
) s;
SQL
fi
if [ -n "${MVS_READER_PASSWORD:-}" ]; then
  "${psql[@]}" -v pw="$MVS_READER_PASSWORD" <<'SQL'
CREATE ROLE mvs_reader LOGIN PASSWORD :'pw';
SELECT mvs.grant_reader('mvs_reader');
SQL
fi

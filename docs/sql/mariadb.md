# Query MVS from MariaDB (and MySQL clients)

MariaDB's CONNECT engine reads a table from any ODBC source, so it reads MVS through an [`mvs-postgres`](postgres.md)
server with the PostgreSQL ODBC driver. Nothing is copied into MariaDB: each query reads the namespace through the
server. The server needs `mariadb-plugin-connect`, `odbc-postgresql` and `unixodbc` (Debian and Ubuntu package names).

```sql
INSTALL SONAME 'ha_connect';
CREATE DATABASE notes;
CREATE TABLE notes.docs (document_id VARCHAR(64), title TEXT, n BIGINT)
  ENGINE=CONNECT TABLE_TYPE=ODBC TABNAME='ns_77046edabf.docs' OPTION_LIST='Memory=2'
  CONNECTION='Driver=PostgreSQL Unicode;Server=mvs-postgres.internal;Port=5432;Database=postgres;UID=mvs_reader;PWD=reader-secret;';
SELECT count(*), max(n) FROM notes.docs;
```

- `Memory=2` lets CONNECT sort and join; it holds one query's rows in memory and keeps nothing.
- Name the columns you want, as above. CONNECT takes no TEXT or BLOB columns, so text is `VARCHAR(n)`, and a row's
  columns share MariaDB's 65,535-byte row limit (about 16,000 characters in utf8mb4). Left to discover them, CONNECT
  sizes text columns itself: 255 characters on a narrow collection (cutting long text and vectors), and on a wide one
  the table is refused for passing the row limit. Declare the columns a query needs, with widths that hold them.
- MySQL itself has no engine that reads another kind of database (its FEDERATED engine reaches only MySQL servers),
  so reaching MVS from MySQL takes a copy. MariaDB is the drop-in that does it in place; MySQL clients and drivers
  connect to MariaDB unchanged.

Checked by `sql/e2e.py` ([README.md](README.md#checked-on-every-engine)).

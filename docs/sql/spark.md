# Query MVS from Spark

Two ways, both with no copy.

**JDBC**, from any Spark (Databricks, EMR, Dataproc, a laptop) against an [`mvs-postgres`](postgres.md) server:

```python
df = (spark.read.format("jdbc")
      .option("url", "jdbc:postgresql://mvs-postgres.internal:5432/postgres")
      .option("dbtable", "ns_77046edabf.docs")
      .option("user", "mvs_reader").option("password", "reader-secret")
      .option("driver", "org.postgresql.Driver")
      .load())
df.where("n between 3 and 4").show()
```

Start Spark with the driver: `--packages org.postgresql:postgresql:42.7.4`. Spark pushes the filter and the column
list down to PostgreSQL.

**In process from Python**, reading the namespace's files directly: `mvs.spark(spark, root, "docs")`
(`pip install "mvs-format[spark]"`, [`../integrations.md`](../integrations.md)).

The JDBC path is checked by `sql/e2e.py` ([README.md](README.md#checked-on-every-engine)) with Spark 4.3.

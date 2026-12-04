// The Postgres JDBC driver Looker connects with, run against `python -m mvs serve`.
//
//   java -cp postgresql.jar lifecycle/LookerJdbc.java <jdbc url> <user> <password> <queries file>
//
// The queries file holds one query per line as "<id>\t<sql>". Each runs as a PreparedStatement (the extended query
// protocol, as Looker sends it). Output, one record per line, tab separated:
//   META  <schema> <table> <column> <type name>   from DatabaseMetaData.getColumns, what Looker's schema browser reads
//   ROW   <id> <value> ...                         getString of every column; \N for SQL NULL
//   END   <id> <row count>
//   ERR   <id> <message>
// The exit code is 0 when every query ran, 1 when one failed, 2 when it could not connect.

import java.nio.file.Files;
import java.nio.file.Paths;
import java.sql.*;
import java.util.List;

public class LookerJdbc {
    static String clean(String s) {
        return s == null ? "\\N" : s.replace("\\", "\\\\").replace("\t", "\\t").replace("\n", "\\n");
    }

    public static void main(String[] a) throws Exception {
        List<String> lines = Files.readAllLines(Paths.get(a[3]));
        Connection c;
        try {
            c = DriverManager.getConnection(a[0], a[1], a[2]);
        } catch (SQLException e) {
            System.out.println("ERR\tconnect\t" + clean(e.getMessage()));
            System.exit(2);
            return;
        }
        int bad = 0;
        try (ResultSet rs = c.getMetaData().getColumns(null, null, "%", "%")) {
            while (rs.next()) {
                System.out.println("META\t" + clean(rs.getString("TABLE_SCHEM")) + "\t" + clean(rs.getString("TABLE_NAME"))
                        + "\t" + clean(rs.getString("COLUMN_NAME")) + "\t" + clean(rs.getString("TYPE_NAME")));
            }
        } catch (SQLException e) {
            bad++;
            System.out.println("ERR\tmeta\t" + clean(e.getMessage()));
        }
        for (String line : lines) {
            if (line.isEmpty()) continue;
            int t = line.indexOf('\t');
            String id = line.substring(0, t), sql = line.substring(t + 1);
            try (PreparedStatement ps = c.prepareStatement(sql); ResultSet rs = ps.executeQuery()) {
                int n = rs.getMetaData().getColumnCount(), rows = 0;
                while (rs.next()) {
                    StringBuilder b = new StringBuilder("ROW\t").append(id);
                    for (int i = 1; i <= n; i++) b.append('\t').append(clean(rs.getString(i)));
                    System.out.println(b);
                    rows++;
                }
                System.out.println("END\t" + id + "\t" + rows);
            } catch (SQLException e) {
                bad++;
                System.out.println("ERR\t" + id + "\t" + clean(e.getMessage()));
            }
        }
        c.close();
        System.exit(bad == 0 ? 0 : 1);
    }
}

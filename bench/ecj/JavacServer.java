import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;

/** Runs javac (or javap, after a leading "javap" field) in-process per tab-separated line "outfile\targ...". Replies with the exit code. */
class JavacServer {
    public static void main(String[] args) throws Exception {
        var in = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8));
        var out = new PrintStream(new FileOutputStream(FileDescriptor.out), true, StandardCharsets.UTF_8);
        System.setOut(new PrintStream(OutputStream.nullOutputStream()));
        var javap = java.util.spi.ToolProvider.findFirst("javap").orElseThrow();
        String line;
        while ((line = in.readLine()) != null) {
            String[] parts = line.split("\t");
            var buffer = new StringWriter();
            int rc;
            try (var writer = new PrintWriter(buffer)) {
                if (parts[0].equals("javap")) {
                    parts = Arrays.copyOfRange(parts, 1, parts.length);
                    rc = javap.run(writer, writer, Arrays.copyOfRange(parts, 1, parts.length));
                } else {
                    rc = com.sun.tools.javac.Main.compile(Arrays.copyOfRange(parts, 1, parts.length), writer);
                }
            } catch (Throwable t) {
                rc = 99;
                buffer.write("JavacServer: " + t);
            }
            Files.writeString(Path.of(parts[0]), buffer.toString(), StandardCharsets.UTF_8);
            out.println(rc);
        }
    }
}

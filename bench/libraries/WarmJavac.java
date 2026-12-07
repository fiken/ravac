import java.io.IOException;
import java.io.OutputStream;
import java.io.UncheckedIOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.List;
import javax.tools.ToolProvider;

/** Times javac in one long-lived JVM, as in a Gradle daemon or mvnd. Prints samples in ms. */
class WarmJavac {
    public static void main(String[] args) throws Exception {
        var javac = ToolProvider.getSystemJavaCompiler();
        String argfile = args[0];
        Path out = Path.of(args[1]);
        int warmups = Integer.parseInt(args[2]);
        int runs = Integer.parseInt(args[3]);
        List<Double> samples = new ArrayList<>();
        for (int i = 0; i < warmups + runs; i++) {
            delete(out);
            System.gc();
            long start = System.nanoTime();
            int rc = javac.run(null, OutputStream.nullOutputStream(), OutputStream.nullOutputStream(),
                    "-d", out.toString(), "@" + argfile);
            double ms = (System.nanoTime() - start) / 1e6;
            if (rc != 0) {
                System.err.println("javac failed with exit code " + rc);
                System.exit(1);
            }
            if (i >= warmups) {
                samples.add(ms);
            }
        }
        System.out.println(samples);
    }

    private static void delete(Path dir) throws IOException {
        if (!Files.exists(dir)) {
            return;
        }
        try (var paths = Files.walk(dir)) {
            paths.sorted(Comparator.reverseOrder()).forEach(p -> {
                try {
                    Files.delete(p);
                } catch (IOException e) {
                    throw new UncheckedIOException(e);
                }
            });
        }
    }
}

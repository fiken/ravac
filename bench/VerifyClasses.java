import java.nio.file.Files;
import java.nio.file.Path;

class VerifyClasses {
    public static void main(String[] args) throws Exception {
        Path root = Path.of(args[0]);
        try (var paths = Files.walk(root)) {
            var files = paths.filter(p -> p.toString().endsWith(".class") && !p.endsWith("module-info.class")
                    && !root.relativize(p).startsWith("META-INF")).sorted().toList();
            for (Path file : files) {
                String relative = root.relativize(file).toString();
                String name = relative.substring(0, relative.length() - 6).replace(java.io.File.separatorChar, '.');
                Class<?> c = Class.forName(name, false, VerifyClasses.class.getClassLoader());
                c.getDeclaredMethods();
                c.getDeclaredConstructors();
                c.getDeclaredFields();
            }
            System.out.println("JVM verified " + files.size() + " class files");
        }
    }
}

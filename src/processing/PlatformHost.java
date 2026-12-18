package ravac.host;

import com.sun.tools.javac.file.JavacFileManager;
import com.sun.tools.javac.platform.PlatformDescription;
import com.sun.tools.javac.platform.PlatformUtils;
import com.sun.tools.javac.util.Context;
import com.sun.tools.javac.util.Log;
import java.io.File;
import java.io.IOException;
import java.lang.module.ModuleFinder;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import javax.tools.StandardJavaFileManager;
import javax.tools.StandardLocation;

final class PlatformHost {
    static int run(Path scratch, List<String> options, List<String> args) throws Exception {
        String spec = args.get(0);
        try (PlatformDescription platform = PlatformUtils.lookupPlatformDescription(spec)) {
            var log = Log.instance(new Context());
            if (platform == null) {
                System.err.println("error: release version " + spec + " not supported");
                log.printLines(Log.PrefixKind.JAVAC, "msg.usage", "javac");
                return 2;
            }
            if (!args.get(1).isEmpty()) options.add(args.get(1));
            String executable = args.get(2);
            int end = 4 + Integer.parseInt(args.get(3));
            var inputs = args.subList(4, end);
            int nativeStart = end + 1 + Integer.parseInt(args.get(end));
            var vm = args.subList(end + 1, nativeStart);
            var nativeArgs = new ArrayList<>(args.subList(nativeStart, args.size()));
            var resolved = new ArrayList<>(List.of("--source", platform.getSourceVersion(),
                                                    "--target", platform.getTargetVersion()));
            var extra = platform.getAdditionalOptions();
            if (extra.stream().anyMatch(s -> s.equals("--release") || s.startsWith("--release=")))
                throw new IllegalArgumentException("recursive platform release option");
            resolved.addAll(extra);
            var manager = platform.getFileManager();
            if (manager.getClass() != JavacFileManager.class)
                throw new IllegalArgumentException("ravac: unsupported platform file manager " + manager.getClass().getName());
            var files = (StandardJavaFileManager) manager;
            addLocations(files, resolved);
            var systems = files.getLocationAsPaths(StandardLocation.SYSTEM_MODULES);
            if (systems == null || !systems.iterator().hasNext())
                throw new IllegalArgumentException("ravac: missing system image in platform file manager");
            Path system = systems.iterator().next();
            options.addAll(resolved);
            if (!system.equals(Path.of(System.getProperty("java.home"))))
                options.addAll(List.of("--system", system.toString()));
            nativeArgs.addAll(resolved);
            boolean only = false;
            boolean none = false;
            for (String option : options) {
                if (option.startsWith("-proc:")) {
                    only = option.equals("-proc:only");
                    none = option.equals("-proc:none");
                }
            }
            only |= options.contains("-Xprint");
            int code = ProcessorHost.process(scratch, options, inputs, only, platform, spec, !none || only);
            if (code != 0 || only) return code;
            var generatedSources = Files.readString(scratch.resolve("sources"));
            for (String source : generatedSources.split("\\x00"))
                if (!source.isEmpty()) nativeArgs.add(source);
            if (!inputs.isEmpty() && inputs.stream().noneMatch(path -> path.endsWith(".java")) && generatedSources.isEmpty()) {
                if (!none) return 0;
                nativeArgs.addAll(inputs);
            }
            Path generated = scratch.resolve("classes");
            if (Files.isDirectory(generated)) {
                var paths = new ArrayList<String>();
                paths.add(generated.toString());
                for (Path path : files.getLocationAsPaths(StandardLocation.CLASS_PATH))
                    paths.add(path.toString());
                nativeArgs.addAll(List.of("--class-path", String.join(File.pathSeparator, paths)));
            }
            nativeArgs.add("-proc:none");
            var command = new ArrayList<String>();
            command.add(executable);
            for (String arg : vm) command.add("-J" + arg);
            for (String arg : nativeArgs) command.add(arg.startsWith("@") ? "@" + arg : arg);
            var builder = new ProcessBuilder(command).inheritIO();
            builder.environment().remove("JDK_JAVAC_OPTIONS");
            Path messages = scratch.resolve("listener-messages");
            if (Files.exists(messages)) builder.environment().put("RAVAC_PLATFORM_LISTENER_MESSAGES", messages.toString());
            else builder.environment().remove("RAVAC_PLATFORM_LISTENER_MESSAGES");
            if (Files.exists(scratch.resolve("deprecated")))
                builder.environment().put("RAVAC_PLATFORM_DEPRECATED", scratch.resolve("deprecated").toString());
            else builder.environment().remove("RAVAC_PLATFORM_DEPRECATED");
            builder.environment().put("RAVAC_PLATFORM_SYSTEM", system.toString());
            builder.environment().put("RAVAC_PLATFORM_MESSAGES",
                    log.localize("count.warn", "1").equals("compiler.misc.count.warn") ? "keys" : "text");
            return builder.start().waitFor();
        } catch (IllegalArgumentException e) {
            System.err.println(e.getMessage());
            return 2;
        }
    }

    private static void addLocations(StandardJavaFileManager files, List<String> options) throws IOException {
        for (var location : StandardLocation.values()) {
            if (!files.hasLocation(location) || location == StandardLocation.SYSTEM_MODULES) continue;
            String flag;
            switch (location) {
                case CLASS_PATH: flag = "--class-path"; break;
                case CLASS_OUTPUT: flag = "-d"; break;
                case SOURCE_PATH: flag = "--source-path"; break;
                case SOURCE_OUTPUT: flag = "-s"; break;
                case ANNOTATION_PROCESSOR_PATH: flag = "--processor-path"; break;
                case ANNOTATION_PROCESSOR_MODULE_PATH: flag = "--processor-module-path"; break;
                case MODULE_PATH: flag = "--module-path"; break;
                case PLATFORM_CLASS_PATH: flag = null; break;
                default: throw new IllegalArgumentException("ravac: unsupported platform location " + location);
            };
            var paths = new ArrayList<String>();
            if (location == StandardLocation.MODULE_PATH || location == StandardLocation.ANNOTATION_PROCESSOR_MODULE_PATH) {
                for (var group : files.listLocationsForModules(location)) {
                    for (var entry : group) {
                        String module = files.inferModuleName(entry);
                        var entries = new ArrayList<Path>();
                        files.getLocationAsPaths(entry).forEach(entries::add);
                        if (entries.size() != 1 || ModuleFinder.of(entries.get(0)).find(module).isEmpty())
                            throw new IllegalArgumentException("ravac: unsupported platform module mapping for " + module);
                        paths.add(entries.get(0).toString());
                    }
                }
            } else {
                for (Path path : files.getLocationAsPaths(location)) paths.add(path.toString());
            }
            if (flag == null) {
                if (!paths.equals(List.of(Path.of(System.getProperty("java.home"), "lib", "modules").toString())))
                    throw new IllegalArgumentException("ravac: unsupported platform boot class path " + paths);
            } else {
                options.add(flag);
                options.add(String.join(File.pathSeparator, paths));
            }
        }
    }
}

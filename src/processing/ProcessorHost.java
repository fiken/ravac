package ravac.host;

import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import javax.tools.*;
import com.sun.source.util.Plugin;
import com.sun.tools.javac.api.BasicJavacTask;
import com.sun.tools.javac.api.JavacTool;
import com.sun.tools.javac.comp.RoundCheck;
import com.sun.tools.javac.comp.CompileStates.CompileState;
import com.sun.tools.javac.tree.JCTree.JCCompilationUnit;
import com.sun.tools.javac.util.Context;
import com.sun.tools.javac.util.Log;
import com.sun.tools.javac.platform.PlatformDescription;
import com.sun.tools.javac.platform.PlatformDescription.PluginInfo;
import javax.annotation.processing.Processor;

// The JDK supplies the JSR 269 language model. Only ravac emits compiled source classes.
class ProcessorHost {
    @com.sun.tools.javac.api.ClientCodeWrapper.Trusted
    static class Output extends ForwardingJavaFileObject<JavaFileObject> {
        final String binaryName;
        boolean written;

        Output(JavaFileObject file, String name) {
            super(file);
            binaryName = name;
        }

        @Override
        public OutputStream openOutputStream() throws IOException {
            return new FilterOutputStream(super.openOutputStream()) {
                @Override public void write(byte[] bytes, int off, int len) throws IOException {
                    out.write(bytes, off, len);
                }
                @Override public void close() throws IOException { super.close(); written = true; }
            };
        }

        @Override
        public Writer openWriter() throws IOException {
            return new FilterWriter(super.openWriter()) {
                @Override public void close() throws IOException { super.close(); written = true; }
            };
        }

        static JavaFileObject original(JavaFileObject file) {
            return file instanceof Output ? ((Output)file).fileObject : file;
        }

        static FileObject original(FileObject file) {
            return file instanceof Output ? ((Output)file).fileObject : file;
        }
    }

    static final class ProcessingCompiler extends com.sun.tools.javac.main.JavaCompiler {
        private final List<Output> generated;
        ProcessingCompiler(Context context, List<Output> generated) { super(context); this.generated = generated; }

        @Override public boolean continueAfterProcessAnnotations() {
            if (shouldStopPolicyIfNoError == CompileState.PROCESS && !taskListener.isEmpty()) {
                shouldStopPolicyIfNoError = CompileState.FLOW;
                if (shouldStopPolicyIfError.isAfter(CompileState.FLOW)) shouldStopPolicyIfError = CompileState.FLOW;
            }
            return super.continueAfterProcessAnnotations();
        }

        @Override public void processAnnotations(com.sun.tools.javac.util.List<JCCompilationUnit> roots,
                                                 Collection<String> classnames) {
            super.processAnnotations(roots, classnames);
            if (errorCount() == 0 && shouldStopPolicyIfNoError == CompileState.FLOW && !taskListener.isEmpty()) {
                var listeners = (ListenerModel)taskListener;
                listeners.freezeInputs(generated);
                ((ListenerModel.ModelLog)log).begin(listeners);
            }
            if (errorCount() > 0 && continueAfterProcessAnnotations()) {
                shouldStopPolicyIfNoError = CompileState.ATTR;
                if (shouldStopPolicyIfError.isAfter(CompileState.LOWER)) shouldStopPolicyIfError = CompileState.LOWER;
            }
        }

        @Override public void reportDeferredDiagnostics() {
            super.reportDeferredDiagnostics();
            ((ListenerModel.ModelLog)log).finish();
        }
    }

    static StandardLocation processorPath(StandardJavaFileManager files) {
        if (files.hasLocation(StandardLocation.ANNOTATION_PROCESSOR_MODULE_PATH))
            return StandardLocation.ANNOTATION_PROCESSOR_MODULE_PATH;
        return files.hasLocation(StandardLocation.ANNOTATION_PROCESSOR_PATH)
                ? StandardLocation.ANNOTATION_PROCESSOR_PATH : StandardLocation.CLASS_PATH;
    }

    static void checkPlugins(Path scratch, List<String> options, boolean raw, List<String> specs)
            throws IOException {
        JavaCompiler compiler = ToolProvider.getSystemJavaCompiler();
        try (var files = compiler.getStandardFileManager(null, null, null)) {
            compiler.getTask(null, files, null, options, null, List.of());
            Set<String> names = new HashSet<>();
            for (Plugin plugin : files.getServiceLoader(processorPath(files), Plugin.class))
                names.add(plugin.getName());
            Set<List<String>> requests = new LinkedHashSet<>();
            for (String spec : specs) requests.add(Arrays.asList(spec.split("\\s+")));
            try (var errors = Files.newBufferedWriter(scratch.resolve("plugin-errors"))) {
                for (var request : requests) {
                    String name = request.isEmpty() ? null : request.get(0);
                    if (names.remove(name)) {
                        errors.write((raw ? "" : "error: ") + "ravac: cannot run javac plug-in " + name + ": JavacTask is required");
                    } else {
                        errors.write("\u0001" + name);
                    }
                    errors.write(0);
                }
            }
        }
    }

    public static void main(String[] args) throws Exception {
        Path scratch = Path.of(args[0]);
        boolean only = args[1].equals("only");
        int end = 3 + Integer.parseInt(args[2]);
        List<String> options = new ArrayList<>(Arrays.asList(args).subList(3, end));
        if (args[1].equals("platform")) {
            System.exit(PlatformHost.run(scratch, options, Arrays.asList(args).subList(end, args.length)));
        }
        if (args[1].equals("plugins")) {
            checkPlugins(scratch, options, Boolean.parseBoolean(args[end]),
                    Arrays.asList(args).subList(end + 1, args.length));
            return;
        }
        String maxRelease = args[end++];
        if (Runtime.version().feature() > Integer.parseInt(maxRelease) && options.stream().noneMatch(
                s -> s.equals("--release") || s.startsWith("--release="))) {
            boolean source = options.stream().anyMatch(s ->
                    s.equals("-source") || s.equals("--source") || s.startsWith("--source="));
            boolean target = options.stream().anyMatch(s ->
                    s.equals("-target") || s.equals("--target") || s.startsWith("--target="));
            if (!source) options.addAll(List.of("-source", maxRelease, "-Xlint:-options"));
            if (!target) options.addAll(List.of("-target", maxRelease));
        }
        int status = process(scratch, options, Arrays.asList(args).subList(end, args.length), only, null, null, true);
        if (status != 0) System.exit(status);
    }

    static int process(Path scratch, List<String> options, List<String> inputs, boolean only,
                       PlatformDescription platform, String release, boolean process) throws IOException {
        if (!only) options.add("-Xlint:-options");
        options.add(process ? "-proc:only" : "-proc:none");
        List<String> classes = new ArrayList<>();
        List<String> sources = new ArrayList<>();
        for (String arg : inputs) (arg.endsWith(".java") ? sources : classes).add(arg);
        JavaCompiler compiler = ToolProvider.getSystemJavaCompiler();
        try (StandardJavaFileManager files = compiler.getStandardFileManager(null, null, null)) {
            List<Output> generated = new ArrayList<>();
            // Preserve the standard file manager's unchecked exceptions for processors.
            @com.sun.tools.javac.api.ClientCodeWrapper.Trusted
            class TrackingFiles extends ForwardingJavaFileManager<StandardJavaFileManager> {
                TrackingFiles() { super(files); }

                @Override
                public JavaFileObject getJavaFileForOutput(Location loc, String name,
                        JavaFileObject.Kind kind, FileObject sibling) throws IOException {
                    var file = super.getJavaFileForOutput(loc, name, kind, Output.original(sibling));
                    var output = new Output(file, name);
                    generated.add(output);
                    return output;
                }
                @Override public boolean isSameFile(FileObject a, FileObject b) {
                    return files.isSameFile(Output.original(a), Output.original(b));
                }
                @Override public String inferBinaryName(Location location, JavaFileObject file) {
                    return files.inferBinaryName(location, Output.original(file));
                }
                @Override public boolean contains(Location location, FileObject file) throws IOException {
                    return files.contains(location, Output.original(file));
                }
                @Override public Location getLocationForModule(Location location, JavaFileObject file) throws IOException {
                    return files.getLocationForModule(location, Output.original(file));
                }
            }
            var context = new Context();
            var deprecated = new ArrayList<RoundCheck.Use>();
            if (!only && process) {
                ListenerModel.install(context);
                RoundCheck.install(context, deprecated::add);
                context.put(ProcessingCompiler.compilerKey,
                        (Context.Factory<com.sun.tools.javac.main.JavaCompiler>) c -> new ProcessingCompiler(c, generated));
            }
            var task = ((JavacTool) compiler).getTask(null, only ? files : new TrackingFiles(), null,
                    options, classes, files.getJavaFileObjectsFromStrings(sources), context);
            if (platform != null) {
                var javac = (BasicJavacTask) task;
                com.sun.tools.javac.util.Options.instance(javac.getContext())
                        .put(com.sun.tools.javac.main.Option.RELEASE, release);
                for (var plugin : platform.getPlugins())
                    plugin.getPlugin().init(javac, plugin.getOptions().entrySet().stream()
                            .map(e -> e.getKey() + "=" + e.getValue()).toArray(String[]::new));
                if (!only && !javac.getTaskListeners().isEmpty())
                    throw new IllegalArgumentException("ravac: platform plug-in requires javac compilation events");
            }
            boolean run = only || options.contains("-processor") || !classes.isEmpty();
            if (process && !run) {
                try {
                    run = files.getServiceLoader(processorPath(files), Processor.class).stream().findFirst().isPresent();
                } catch (ServiceConfigurationError e) {
                    run = true;
                }
            }
            if (platform != null && process) {
                var processors = platform.getAnnotationProcessors();
                if (!processors.isEmpty()) {
                    var javac = (BasicJavacTask) task;
                    javac.getContext().put(PlatformDescription.class, new ProcessorPlatform(platform, processors));
                    run = true;
                }
            }
            if (process && run) {
                try {
                    if (!task.call()) return 1;
                } catch (RuntimeException e) {
                    Throwable cause = e.getCause() == null ? e : e.getCause();
                    cause.printStackTrace(System.err);
                    return 3;
                }
            }
            if (!deprecated.isEmpty()) {
                try (var entries = Files.newBufferedWriter(scratch.resolve("deprecated"))) {
                    for (var use : deprecated) use.write(entries);
                }
            }
            var listeners = !only && process ? (ListenerModel)com.sun.tools.javac.api.MultiTaskListener.instance(context) : null;
            if (listeners != null) listeners.write(scratch, (ListenerModel.ModelLog)Log.instance(context));
            try (var manifest = Files.newOutputStream(scratch.resolve("sources"))) {
                for (Output file : generated) {
                    if (!file.written || listeners != null && !listeners.input(file)) continue;
                    Path path = Path.of(file.toUri());
                    if (file.getKind() == JavaFileObject.Kind.SOURCE) {
                        manifest.write(path.toString().getBytes(StandardCharsets.UTF_8));
                        manifest.write(0);
                    } else if (file.getKind() == JavaFileObject.Kind.CLASS) {
                        Path copy = scratch.resolve("classes").resolve(file.binaryName.replace('.', '/') + ".class");
                        Files.createDirectories(copy.getParent());
                        Files.copy(path, copy);
                    }
                }
            }
        } catch (IllegalArgumentException e) {
            System.err.println(e.getMessage());
            return 2;
        }
        return 0;
    }

    // The outer host owns the description until native code generation has finished.
    static final class ProcessorPlatform implements PlatformDescription {
        final PlatformDescription delegate;
        final List<PluginInfo<Processor>> processors;
        ProcessorPlatform(PlatformDescription delegate, List<PluginInfo<Processor>> processors) {
            this.delegate = delegate;
            this.processors = processors;
        }

        public String getSourceVersion() { return delegate.getSourceVersion(); }
        public String getTargetVersion() { return delegate.getTargetVersion(); }
        public JavaFileManager getFileManager() { return delegate.getFileManager(); }
        public List<PluginInfo<Processor>> getAnnotationProcessors() { return processors; }
        public List<PluginInfo<Plugin>> getPlugins() { return List.of(); }
        public List<String> getAdditionalOptions() { return List.of(); }
        public void close() {}
    }
}

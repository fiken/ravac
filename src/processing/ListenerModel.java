package ravac.host;

import com.sun.source.util.TaskEvent;
import com.sun.tools.javac.api.MultiTaskListener;
import com.sun.tools.javac.code.Symbol;
import com.sun.tools.javac.comp.HostApi;
import com.sun.tools.javac.tree.JCTree.JCCompilationUnit;
import com.sun.tools.javac.tree.TreeInfo;
import com.sun.tools.javac.util.Context;
import com.sun.tools.javac.util.JCDiagnostic;
import com.sun.tools.javac.util.JavacMessages;
import com.sun.tools.javac.util.Log;
import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;

final class ListenerModel extends MultiTaskListener {
    private TaskEvent event;
    private boolean starting;
    private Set<ProcessorHost.Output> inputs;
    private final List<Message> messages = new ArrayList<>();

    private static final class Message {
        final JCDiagnostic diagnostic;
        final TaskEvent event;
        final boolean starting;
        Message(JCDiagnostic diagnostic, TaskEvent event, boolean starting) {
            this.diagnostic = diagnostic;
            this.event = event;
            this.starting = starting;
        }
    }

    private ListenerModel(Context context) { super(context); }

    static void install(Context context) {
        context.put(taskListenerKey, (Context.Factory<MultiTaskListener>) ListenerModel::new);
        context.put(Log.logKey, (Context.Factory<Log>) ModelLog::new);
    }

    @Override public void started(TaskEvent e) { dispatch(e, true); }
    @Override public void finished(TaskEvent e) { dispatch(e, false); }

    private void dispatch(TaskEvent e, boolean start) {
        var previous = event;
        boolean wasStarting = starting;
        event = e;
        starting = start;
        try {
            if (start) super.started(e); else super.finished(e);
        } finally {
            event = previous;
            starting = wasStarting;
        }
    }

    // A source created by an ANALYZE callback misses the final processing round.
    void freezeInputs(List<ProcessorHost.Output> generated) {
        inputs = Collections.newSetFromMap(new IdentityHashMap<>());
        for (var file : generated) if (file.written) inputs.add(file);
    }

    boolean input(ProcessorHost.Output file) { return inputs == null || inputs.contains(file); }

    static final class ModelLog extends HostApi.ProcessorLog {
        private final Context context;
        private ListenerModel model;
        private int previousErrors, previousWarnings, previousSuppressedErrors, previousSuppressedWarnings;

        ModelLog(Context context) { super(context); this.context = context; }

        void begin(ListenerModel listeners) {
            model = listeners;
            previousErrors = nerrors;
            previousWarnings = nwarnings;
            previousSuppressedErrors = nsuppressederrors;
            previousSuppressedWarnings = nsuppressedwarns;
        }

        @Override public void report(JCDiagnostic diagnostic) {
            // The host always runs with -proc:only. javac warns only when the user asked for it.
            if (diagnostic.getCode().equals("compiler.warn.proc.proc-only.requested.no.procs")) return;
            if (model == null || model.event == null) { super.report(diagnostic); return; }
            int errors = nsuppressederrors, warnings = nsuppressedwarns;
            super.report(diagnostic);
            if (errors != nsuppressederrors || warnings != nsuppressedwarns)
                model.messages.add(new Message(diagnostic, model.event, model.starting));
        }

        @Override protected void writeDiagnostic(JCDiagnostic diagnostic) {
            if (model == null) super.writeDiagnostic(diagnostic);
            else if (model.event != null) model.messages.add(new Message(diagnostic, model.event, model.starting));
        }

        // Keep the model's counters live during callbacks. Rust reports diagnostics and writes the classes.
        void finish() {
            if (model == null) return;
            model = null;
            nerrors = previousErrors;
            nwarnings = previousWarnings;
            nsuppressederrors = previousSuppressedErrors;
            nsuppressedwarns = previousSuppressedWarnings;
        }

        String format(JCDiagnostic diagnostic) {
            return getDiagnosticFormatter().format(diagnostic, JavacMessages.instance(context).getCurrentLocale());
        }
    }

    void write(Path scratch, ModelLog log) throws IOException {
        if (messages.isEmpty()) return;
        try (var out = new DataOutputStream(Files.newOutputStream(scratch.resolve("listener-messages")))) {
            for (var message : messages) {
                var diagnostic = message.diagnostic;
                var unit = (JCCompilationUnit)message.event.getCompilationUnit();
                int position = 0;
                String file = "";
                if (unit != null && unit.sourcefile.toUri().getScheme().equals("file")) {
                    file = Path.of(unit.sourcefile.toUri()).toString();
                    var type = (Symbol)message.event.getTypeElement();
                    var tree = type == null ? null : TreeInfo.declarationFor(type, unit);
                    if (tree != null) position = message.starting ? tree.getStartPosition() : tree.getEndPosition(unit.endPositions) - 1;
                }
                out.writeInt(Math.max(0, position));
                out.writeBoolean(message.starting);
                writeString(out, file);
                writeString(out, diagnostic.getCode());
                writeString(out, log.format(diagnostic));
            }
        }
    }

    private static void writeString(DataOutputStream out, String s) throws IOException {
        byte[] bytes = s.getBytes(StandardCharsets.UTF_8);
        out.writeInt(bytes.length);
        out.write(bytes);
    }
}

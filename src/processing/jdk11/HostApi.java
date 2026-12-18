package com.sun.tools.javac.comp;

import com.sun.tools.javac.code.Flags;
import com.sun.tools.javac.code.Symbol;
import com.sun.tools.javac.util.Context;
import com.sun.tools.javac.util.JCDiagnostic.DiagnosticPosition;
import com.sun.tools.javac.util.Log;
import java.util.function.Supplier;

// The parts of Check and Log that differ between the host JDKs.
public abstract class HostApi extends Check {
    static final long GENERATED = Flags.GENERATEDCONSTR;

    HostApi(Context context) { super(context); }

    abstract void noteDeprecated(Supplier<DiagnosticPosition> position, Symbol from, Symbol symbol);

    @Override void checkDeprecated(DiagnosticPosition position, Symbol from, Symbol symbol) {
        super.checkDeprecated(position, from, symbol);
        noteDeprecated(() -> position, from, symbol);
    }

    public static class ProcessorLog extends Log {
        // JDK 11 does not keep counts for diagnostics suppressed by the limits.
        protected int nsuppressederrors, nsuppressedwarns;

        protected ProcessorLog(Context context) { super(context); }
    }
}

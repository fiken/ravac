package com.sun.tools.javac.comp;

import com.sun.tools.javac.code.Flags;
import com.sun.tools.javac.code.Symbol;
import com.sun.tools.javac.util.Context;
import com.sun.tools.javac.util.JCDiagnostic.DiagnosticPosition;
import com.sun.tools.javac.util.Log;
import java.io.IOException;
import java.io.Writer;
import java.nio.file.Path;
import java.util.function.Consumer;
import java.util.function.Supplier;
import javax.tools.JavaFileObject;

// Preserve declaration type uses before the next processing round replaces their symbols.
public final class RoundCheck extends Check {
    public record Use(Path source, int position, Symbol symbol) {
        public void write(Writer output) throws IOException {
            output.append(source.toString()).append('\0').append(Integer.toString(position)).append('\0')
                    .append(symbol.isDeprecatedForRemoval() ? 'r' : 'd')
                    .append(symbol.getQualifiedName()).append('\0')
                    .append(symbol.owner.getQualifiedName()).append('\0');
        }
    }

    private final Log log;
    private final Consumer<Use> uses;

    private RoundCheck(Context context, Consumer<Use> uses) {
        super(context);
        log = Log.instance(context);
        this.uses = uses;
    }

    public static void install(Context context, Consumer<Use> uses) {
        context.put(checkKey, (Context.Factory<Check>) c -> new RoundCheck(c, uses));
    }

    @Override void checkDeprecated(Supplier<DiagnosticPosition> position, Symbol from, Symbol symbol) {
        super.checkDeprecated(position, from, symbol);
        if (!(symbol instanceof Symbol.ClassSymbol) || !symbol.isDeprecated()
                || (!symbol.isDeprecatedForRemoval() && from.isDeprecated())
                || symbol.outermostClass() == from.outermostClass()
                || from instanceof Symbol.MethodSymbol
                        && (from.flags() & (Flags.GENERATEDCONSTR | Flags.GENERATED_MEMBER)) != 0) return;
        JavaFileObject source = log.currentSourceFile();
        if (source == null || !"file".equals(source.toUri().getScheme())) return;
        int offset = position.get().getPreferredPosition();
        if (offset >= 0) uses.accept(new Use(Path.of(source.toUri()), offset, symbol));
    }
}

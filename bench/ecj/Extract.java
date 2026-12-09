import com.sun.source.tree.*;
import com.sun.source.util.*;
import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import java.util.regex.*;
import javax.tools.*;

/** Extracts the String[] source sets of ECJ's regression tests as JSON lines. */
class Extract {
    static final Object UNKNOWN = new Object();

    public static void main(String[] args) throws Exception {
        Path dir = Path.of(args[0]);
        List<Path> files;
        try (var s = Files.list(dir)) {
            files = s.filter(p -> p.getFileName().toString().matches(".*Test(s|SH|_[0-9_]+|[0-9]+)?\\.java"))
                    .sorted().toList();
        }
        var javac = ToolProvider.getSystemJavaCompiler();
        try (var out = new PrintStream(new FileOutputStream(args[1]), true, StandardCharsets.UTF_8)) {
            for (Path file : files) {
                var fm = javac.getStandardFileManager(null, null, StandardCharsets.UTF_8);
                var task = (JavacTask) javac.getTask(null, fm, d -> {}, List.of("-proc:none"), null,
                        fm.getJavaFileObjects(file));
                for (CompilationUnitTree unit : task.parse()) {
                    new Unit(unit, file.getFileName().toString().replace(".java", ""), out).run();
                }
            }
        }
    }

    static final class Unit {
        final CompilationUnitTree unit;
        final String name;
        final PrintStream out;
        final String text;
        final Map<String, ExpressionTree> fields = new HashMap<>();
        final Map<String, Integer> counts = new HashMap<>();
        String suite = "";

        Unit(CompilationUnitTree unit, String name, PrintStream out) throws IOException {
            this.unit = unit;
            this.name = name;
            this.out = out;
            this.text = unit.getSourceFile().getCharContent(true).toString();
        }

        void run() {
            new TreeScanner<Void, Void>() {
                @Override
                public Void visitVariable(VariableTree v, Void p) {
                    if (v.getInitializer() != null) fields.putIfAbsent(v.getName().toString(), v.getInitializer());
                    return null;
                }

                @Override
                public Void visitMethod(MethodTree m, Void p) {
                    if (m.getName().contentEquals("suite") || m.getName().contentEquals("testClass")) {
                        suite += source(m);
                    }
                    return null;
                }
            }.scan(unit, null);
            new TreeScanner<Void, Void>() {
                @Override
                public Void visitMethod(MethodTree m, Void p) {
                    if (m.getBody() != null) method(m);
                    return null;
                }
            }.scan(unit, null);
        }

        String source(Tree t) {
            var jc = (com.sun.tools.javac.tree.JCTree) t;
            int start = com.sun.tools.javac.tree.TreeInfo.getStartPos(jc);
            int end = com.sun.tools.javac.tree.TreeInfo.getEndPos(jc, ((com.sun.tools.javac.tree.JCTree.JCCompilationUnit) unit).endPositions);
            if (start < 0 || end < start) return "";
            return text.substring(start, Math.min(end, text.length()));
        }

        long line(Tree t) {
            return unit.getLineMap().getLineNumber(((com.sun.tools.javac.tree.JCTree) t).getStartPosition());
        }

        void method(MethodTree m) {
            String mname = m.getName().toString();
            Map<String, ExpressionTree> locals = new HashMap<>();
            Set<String> reassigned = new HashSet<>();
            List<MethodInvocationTree> calls = new ArrayList<>();
            List<AssignmentTree> assigns = new ArrayList<>();
            new TreeScanner<Void, Void>() {
                @Override
                public Void visitVariable(VariableTree v, Void p) {
                    if (v.getInitializer() != null) {
                        if (locals.containsKey(v.getName().toString())) reassigned.add(v.getName().toString());
                        locals.put(v.getName().toString(), v.getInitializer());
                    }
                    return super.visitVariable(v, p);
                }

                @Override
                public Void visitAssignment(AssignmentTree a, Void p) {
                    assigns.add(a);
                    if (a.getVariable() instanceof IdentifierTree id) {
                        if (locals.containsKey(id.getName().toString())) reassigned.add(id.getName().toString());
                        locals.put(id.getName().toString(), a.getExpression());
                    }
                    return super.visitAssignment(a, p);
                }

                @Override
                public Void visitCompoundAssignment(CompoundAssignmentTree a, Void p) {
                    if (a.getVariable() instanceof IdentifierTree id) reassigned.add(id.getName().toString());
                    return super.visitCompoundAssignment(a, p);
                }

                @Override
                public Void visitMethodInvocation(MethodInvocationTree c, Void p) {
                    calls.add(c);
                    return super.visitMethodInvocation(c, p);
                }
            }.scan(m.getBody(), null);
            for (String r : reassigned) locals.put(r, null);
            String body = source(m);
            new TreePathScanner<Void, Void>() {
                @Override
                public Void visitNewArray(NewArrayTree a, Void p) {
                    var inits = a.getInitializers();
                    if (inits != null && inits.size() >= 2 && inits.size() % 2 == 0) {
                        Object first = eval(inits.get(0), locals);
                        if (first instanceof String s && (s.endsWith(".java") || s.endsWith(".txt") || s.endsWith(".properties"))) {
                            emit(m, mname, a, getCurrentPath(), locals, calls, assigns, body);
                            return null;
                        }
                    }
                    return super.visitNewArray(a, p);
                }
            }.scan(new TreePath(new TreePath(unit), m.getBody()), null);
        }

        void emit(MethodTree m, String mname, NewArrayTree a, TreePath path, Map<String, ExpressionTree> locals,
                List<MethodInvocationTree> calls, List<AssignmentTree> assigns, String body) {
            int n = counts.merge(mname, 1, Integer::sum);
            String id = name + "." + mname + (n > 1 ? "#" + n : "");
            List<String> files = new ArrayList<>();
            String error = null;
            for (var e : a.getInitializers()) {
                Object v = eval(e, locals);
                if (!(v instanceof String s)) {
                    error = "unevaluable: " + source(e).lines().findFirst().orElse("");
                    break;
                }
                files.add(s);
            }
            long pos = ((com.sun.tools.javac.tree.JCTree) a).getStartPosition();
            String kind = null;
            String expected = null;
            List<String> hints = new ArrayList<>();
            List<String> call = new ArrayList<>();
            Tree parent = path.getParentPath().getLeaf();
            MethodInvocationTree direct = parent instanceof MethodInvocationTree mi && mi.getArguments().contains(a) ? mi : null;
            if (direct == null) {
                for (var c : calls) {
                    long cp = ((com.sun.tools.javac.tree.JCTree) c).getStartPosition();
                    String cn = callName(c);
                    if (cp > pos && cn.matches("run.*Test.*")) {
                        direct = c;
                        break;
                    }
                }
            }
            if (direct != null) {
                kind = callName(direct);
                var args = direct.getArguments();
                int idx = args.indexOf(a);
                for (int i = 0; i < args.size(); i++) {
                    String s = source(args.get(i));
                    if (s.contains("Javac") || s.contains("Eclipse") || s.contains("Excuse") || s.contains("forRelease")) hints.add(s);
                }
                if (idx >= 0 && idx + 1 < args.size() && kind.startsWith("runConformTest")) {
                    Object v = eval(args.get(idx + 1), locals);
                    if (v instanceof String s) expected = s;
                }
                if (idx >= 0 && kind.startsWith("runNegativeTest")) {
                    for (int i = idx + 1; i < args.size(); i++) {
                        Object v = eval(args.get(i), locals);
                        if (v instanceof String s) { expected = s; break; }
                    }
                }
            }
            for (var as : assigns) {
                String target = source(as.getVariable());
                if (target.endsWith("javacTestOptions") || target.endsWith("expectedJavacOutputString")) hints.add(source(as));
                if (target.endsWith("expectedOutputString") && expected == null) {
                    Object v = eval(as.getExpression(), locals);
                    if (v instanceof String s) expected = s;
                }
                if (target.endsWith("vmArguments")) hints.add(source(as));
            }
            var opts = new TreeSet<String>();
            Matcher mo = Pattern.compile("(OPTION_[A-Za-z]+|VERSION_[0-9_]+|JDK[0-9_]+|enable-preview|complianceLevel\\s*[<>=!]+\\s*[A-Za-z_.]*JDK[0-9_]+)").matcher(body);
            while (mo.find()) opts.add(mo.group(1).replaceAll("\\s+", "").replace("ClassFileConstants.", ""));
            var sb = new StringBuilder("{");
            field(sb, "id", id).append(',');
            field(sb, "class", name).append(',');
            field(sb, "method", mname).append(',');
            sb.append("\"line\":").append(line(a)).append(',');
            field(sb, "kind", kind).append(',');
            field(sb, "suite", suite.replaceAll("\\s+", " ")).append(',');
            if (error != null) field(sb, "error", error).append(',');
            field(sb, "expected", expected).append(',');
            sb.append("\"hints\":").append(list(hints)).append(',');
            sb.append("\"options\":").append(list(new ArrayList<>(opts))).append(',');
            sb.append("\"files\":").append(error == null ? list(files) : "[]").append('}');
            out.println(sb);
        }

        static String callName(MethodInvocationTree c) {
            var s = c.getMethodSelect();
            if (s instanceof MemberSelectTree ms) return ms.getIdentifier().toString();
            if (s instanceof IdentifierTree id) return id.getName().toString();
            return "";
        }

        Object eval(ExpressionTree e, Map<String, ExpressionTree> locals) {
            return eval(e, locals, 0);
        }

        Object eval(ExpressionTree e, Map<String, ExpressionTree> locals, int depth) {
            if (depth > 50) return UNKNOWN;
            switch (e) {
                case LiteralTree l -> {
                    return l.getValue() == null ? "null" : l.getValue();
                }
                case ParenthesizedTree p -> {
                    return eval(p.getExpression(), locals, depth + 1);
                }
                case BinaryTree b when b.getKind() == Tree.Kind.PLUS -> {
                    Object l = eval(b.getLeftOperand(), locals, depth + 1);
                    Object r = eval(b.getRightOperand(), locals, depth + 1);
                    if (l == UNKNOWN || r == UNKNOWN) return UNKNOWN;
                    if (l instanceof String || r instanceof String) return String.valueOf(l) + r;
                    if (l instanceof Integer x && r instanceof Integer y) return x + y;
                    return UNKNOWN;
                }
                case ConditionalExpressionTree c -> {
                    Object cond = condition(c.getCondition());
                    if (cond == Boolean.TRUE) return eval(c.getTrueExpression(), locals, depth + 1);
                    if (cond == Boolean.FALSE) return eval(c.getFalseExpression(), locals, depth + 1);
                    return UNKNOWN;
                }
                case IdentifierTree id -> {
                    String n = id.getName().toString();
                    if (locals.containsKey(n)) {
                        var v = locals.get(n);
                        return v == null ? UNKNOWN : eval(v, Map.of(), depth + 1);
                    }
                    var f = fields.get(n);
                    return f == null ? UNKNOWN : eval(f, Map.of(), depth + 1);
                }
                case MemberSelectTree ms -> {
                    String q = source(ms.getExpression());
                    if (q.equals("this") || q.equals(name)) {
                        var f = fields.get(ms.getIdentifier().toString());
                        return f == null ? UNKNOWN : eval(f, Map.of(), depth + 1);
                    }
                    return UNKNOWN;
                }
                default -> {
                    return UNKNOWN;
                }
            }
        }

        Object condition(ExpressionTree c) {
            String s = source(c).replaceAll("\\s+", "");
            Matcher m = Pattern.compile("^\\(?this\\.complianceLevel([<>=!]+)(?:ClassFileConstants\\.)?JDK([0-9_]+)\\)?$").matcher(s);
            if (m.matches()) {
                int level = level(m.group(2));
                int current = 21;
                return switch (m.group(1)) {
                    case "<" -> current < level;
                    case "<=" -> current <= level;
                    case ">" -> current > level;
                    case ">=" -> current >= level;
                    case "==" -> current == level;
                    case "!=" -> current != level;
                    default -> null;
                };
            }
            return null;
        }

        static int level(String jdk) {
            String[] p = jdk.split("_");
            return p[0].equals("1") ? Integer.parseInt(p[1]) : Integer.parseInt(p[0]);
        }

        static StringBuilder field(StringBuilder sb, String k, String v) {
            sb.append('"').append(k).append("\":");
            if (v == null) return sb.append("null");
            return quote(sb, v);
        }

        static String list(List<String> xs) {
            var sb = new StringBuilder("[");
            for (int i = 0; i < xs.size(); i++) {
                if (i > 0) sb.append(',');
                quote(sb, xs.get(i));
            }
            return sb.append(']').toString();
        }

        static StringBuilder quote(StringBuilder sb, String s) {
            sb.append('"');
            for (int i = 0; i < s.length(); i++) {
                char c = s.charAt(i);
                switch (c) {
                    case '"' -> sb.append("\\\"");
                    case '\\' -> sb.append("\\\\");
                    case '\n' -> sb.append("\\n");
                    case '\r' -> sb.append("\\r");
                    case '\t' -> sb.append("\\t");
                    default -> {
                        if (c < 0x20 || c > 0x7e) sb.append(String.format("\\u%04x", (int) c));
                        else sb.append(c);
                    }
                }
            }
            return sb.append('"');
        }
    }
}

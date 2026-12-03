import java.io.*;
import java.nio.ByteBuffer;
import java.nio.file.*;
import java.util.*;

// Run with JDK 21: java tools/GenerateIdentifierTable.java src/syntax/identifiers.bin
class GenerateIdentifierTable {
    public static void main(String[] args) throws IOException {
        if (Runtime.version().feature() != 21) throw new IllegalStateException("requires JDK 21");
        var pages = new LinkedHashMap<ByteBuffer, Integer>();
        var table = new ByteArrayOutputStream();
        for (int base = 0; base <= Character.MAX_CODE_POINT; base += 256) {
            byte[] page = new byte[64];
            for (int i = 0; i < 256; i++) {
                int cp = base + i;
                int kind;
                if (Character.isJavaIdentifierStart(cp)) kind = 2;
                else if (Character.isBmpCodePoint(cp) && Character.isIdentifierIgnorable(cp)) kind = 3;
                else if (Character.isJavaIdentifierPart(cp)) kind = 1;
                else kind = 0;
                page[i / 4] |= (byte)(kind << (2 * (i % 4)));
            }
            int index = pages.computeIfAbsent(ByteBuffer.wrap(page), p -> pages.size());
            if (index > 255) throw new IllegalStateException("page index overflow");
            table.write(index);
        }
        for (var page : pages.keySet()) table.write(page.array());
        Files.write(Path.of(args[0]), table.toByteArray());
    }
}

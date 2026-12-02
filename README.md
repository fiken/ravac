# ravac

En Java-kompilator skrevet i Rust. Første versjon leser én klasse per kildefil, registrerer klassene og medlemssignaturene fra alle filene og skriver JVM-bytekode for Java 21. Oppgi alle kildefiler som hører sammen i samme kall.

```sh
cargo build --release
target/release/ravac -d out examples/mutual/Main.java examples/mutual/Worker.java
java -Xverify:all -cp out demo.Main
```

Programmet skriver `18` og `5` på hver sin linje. `Main` oppretter en `Worker` og kaller `compute` med to argumentverdier. Den ene grenen kaller tilbake til `Main.twice`.

## Språkstøtte

- Klasser i samme pakke, instansfelt, konstruktører med implisitt `super()`, statiske metoder og instansmetoder.
- `int`, referanser til innsendte klasser, `void` og `String[]` i eksempelvis `main`.
- Initialiserte lokale variabler, tilordning, heltallsaritmetikk, `return` og `if`/`else` med heltallssammenligning.
- Standardbibliotekkallet `System.out.println(int)` er innebygd. Importer, eksterne JAR-er, arv, overlasting og generics ligger utenfor denne versjonen.

## Verifisering

Kjør `cargo test` med JDK 21 eller nyere på `PATH`, eller sett `JAVA_HOME`. Integrasjonstesten sammenligner standardutdata med `javac --release 21`, kjører begge programmene med `java -Xverify:all` og prøver begge rekkefølger på kildefilene.

[Referansemåling for kompileringstid](bench/README.md)

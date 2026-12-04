# ravac

En Java-kompilator skrevet i Rust. Ravac registrerer typene og medlemssignaturene på tvers av kildefilene og skriver som standard JVM-bytekode for Java 21. En kildefil kan inneholde flere toppnivåtyper. Kompiler kilder sammen eller bruk `-cp` for ferdigbygde klasser i kataloger og JAR-er. Ravac finner kildeavhengigheter på `--source-path`, eller på classpath når kildesøkestien er utelatt. Med `-implicit:none` skriver ravac bare klassefiler for eksplisitte kildefiler. `JAVA_HOME` eller `--system` velger JDK for oppslag i JDK-modulene. Ved kompilering på classpath kan `--add-modules` legge til systemmoduler og `--add-exports modul/pakke=ALL-UNNAMED` gi tilgang til en intern pakke.

```sh
cargo build --release
target/release/ravac -d out examples/mutual/Main.java examples/mutual/Worker.java
java -Xverify:all -cp out demo.Main
```

Programmet skriver `18` og `5` på hver sin linje. `Main` oppretter en `Worker` og kaller `compute` med to argumentverdier. Den ene grenen kaller tilbake til `Main.twice`.

Med `JAVA_HOME` satt velger `--release 8` til `--release 21` klassefilversjon og JDK-API. For eldre utgaver leser ravac API-signaturene fra JDK-ens `lib/ct.sym`.

Kildekodingen er UTF-8 som standard. `-encoding navn` gjelder også kilder funnet på kildesøkestien og i JAR-er. Ravac støtter UTF-8, UTF-16, UTF-16BE, UTF-16LE, US-ASCII, ISO-8859-1 og Windows-1252.

Java-identifikatorer følger tegntabellen i JDK 21. For eksempel er `€pris` et gyldig feltnavn, og `a\u200db` og `ab` betegner samme variabel. En uparret UTF-16-surrogatkode kan brukes i en `char`-literal. I strengliteraler og tekstblokker gir den fortsatt en kompileringsfeil.

Ravac inkluderer kildefilnavn og linjenumre som standard. Bruk `-g` for lokale variabler og generiske signaturer, `-g:vars,lines,source` for å velge opplysninger, eller `-g:none` for å slå dem av.

`-Xlint:cast` varsler om overflødige casts. `-Xlint:overrides` varsler når en klasse overstyrer `equals` uten en egen eller arvet `hashCode`, og når metoder endrer mellom array og varargs ved overstyring.

Fra kildeversjon 9 varsler ravac når en deklarasjon har Javadoc-taggen `@deprecated` uten annotasjonen `@Deprecated`. Bruk `-Xlint:dep-ann` for å aktivere varselet på Java 8, eller `@SuppressWarnings("dep-ann")` for å dempe det lokalt.

Med `-Xlint:unchecked` viser ravac kildeposisjoner for blant annet ukontrollerte typekonverteringer, kall på råtyper og generiske varargs. `@SuppressWarnings("unchecked")` demper dem i deklarasjonen. `-Werror` gjør advarsler til kompileringsfeil. `-nowarn` og `-Xlint:none` demper valgfrie advarsler. `-Xmaxerrs N` og `-Xmaxwarns N` begrenser antall viste feil og advarsler (standard 100 per kategori, 0 viser alle).

Bruk `-parameters` når rammeverk leser parameternavn via refleksjon.

## Annotasjonsprosessorer

`-processor navn` velger prosessorer. Med `--processor-path katalog-eller-jar` eller `-proc:full` kan ravac også finne dem via `META-INF/services/javax.annotation.processing.Processor`. Uten egen prosessorsti brukes classpath. `-Akey=value` sender valg til prosessoren. `-s katalog` velger hvor genererte Java-kilder skrives.

Ved eksplisitt annotasjonsbehandling starter ravac en JVM fra `JAVA_HOME` eller `PATH`. Prosessorene bruker JDK-ens JSR 269-implementasjon og språkmodell. Ravac kompilerer deretter de opprinnelige og genererte Java-kildene. `-proc:only` avslutter etter prosessorrundene. Ved vanlige bygg og med `-proc:none` kjører hele kompileringen i Rust.

## Språkstøtte

- Klasser i samme pakke, instansfelt, konstruktører med implisitt `super()`, eksplisitt `super(...)` eller delegering med `this(...)`, statiske metoder og instansmetoder.
- `int`, `long`, `boolean`, referanser til innsendte klasser, `void` og `String`/`String[]` i eksempelvis `main`.
- Initialiserte lokale variabler, tilordning, heltallsaritmetikk, `return` og `if`/`else` med heltallssammenligning.
- Standardbibliotekkallet `System.out.println` støtter heltall, boolske verdier og strenger. Enkelttypeimporter, pakkeimporter, statiske felt og overlasting med referansetyper og varargs støttes. Underklasser kan lese arvede felt, overstyre metoder og deklarere kontrollerte unntak. Parameteriserte felt og metoder beholder JVM-signaturene sine. Kompilatoren støtter også målstyrt `new ArrayList<>()` i typede listefelt.

ravac støtter abstrakte metoder, grensesnitt med abstrakte metoder, `implements`, `super.metode(...)`, enum-konstanter og klassekonstanter. Statiske initialiseringsblokker og konstantfelt støttes. Metodekropper kan bruke strengkonkatenering, kortsluttende betingelser, `switch` over enumverdier, `while`, `for` over arrayer og `try` med én eller flere `catch`-blokker.

## Verifisering

Kjør `cargo test` med JDK 21 eller nyere på `PATH`, eller sett `JAVA_HOME`. Integrasjonstesten sammenligner standardutdata med `javac --release 21`, kjører begge programmene med `java -Xverify:all` og prøver begge rekkefølger på kildefilene.

## Delmål

1. Kompiler en uendret produksjonsklasse fra den låste commons-asic-revisjonen og kjør den sammen med de eksisterende testene.
2. Les klassesignaturer fra JDK og modulens classpath. Bygg de genererte JAXB-typene med korrekte annotasjoner og generiske signaturer.
3. Bygg alle produksjonsklassene fra kilde med ravac og kjør hele commons-asic-testsuiten på en ren byggemappe.
5. Mål rene og inkrementelle bygg mot referansen, profiler flaskehalsene og verifiser resultat og tester etter hver optimalisering.

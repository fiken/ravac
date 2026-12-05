# ravac

En Java-kompilator skrevet i Rust. Ravac registrerer typene og medlemssignaturene på tvers av kildefilene og skriver som standard JVM-bytekode for samme Java-versjon som JDK-en i `JAVA_HOME`, slik javac gjør, opptil Java 25. En kildefil kan inneholde flere toppnivåtyper. Kompiler kilder sammen eller bruk `-cp` for ferdigbygde klasser i kataloger og JAR-er. Ravac finner kildeavhengigheter på `--source-path`, eller på classpath når kildesøkestien er utelatt. Med `-implicit:none` skriver ravac bare klassefiler for eksplisitte kildefiler. `JAVA_HOME` eller `--system` velger JDK for oppslag i JDK-modulene. Ved kompilering på classpath kan `--add-modules` legge til systemmoduler og `--add-exports modul/pakke=ALL-UNNAMED` gi tilgang til en intern pakke.

```sh
cargo build --release
target/release/ravac -d out examples/mutual/Main.java examples/mutual/Worker.java
java -Xverify:all -cp out demo.Main
```

Programmet skriver `18` og `5` på hver sin linje. `Main` oppretter en `Worker` og kaller `compute` med to argumentverdier. Den ene grenen kaller tilbake til `Main.twice`.

Med `JAVA_HOME` satt velger `--release 8` til `--release 25` klassefilversjon og JDK-API, opptil versjonen til JDK-en. For eldre utgaver enn JDK-en leser ravac API-signaturene fra JDK-ens `lib/ct.sym`. Klassene i JDK-en selv leses fra `lib/modules`, eller fra `jmods` når JDK-en ikke har `lib/modules`. Fra `--release 25` null-sjekker konstruktører i indre klasser den omsluttende instansen, slik javac 25 gjør.

Ravac kompilerer én navngitt modul per kjøring. Med `--module-source-path src -d out` hentes modulbeskrivelsen fra `src/<modul>/module-info.java`, og klassefilene skrives til `out/<modul>`. Modulroten kan også oppgis som `modul=sti` eller med `*` som modulkatalog i stien. Bruk `-p` eller `--module-path` for modulavhengigheter og `--module-version` for å sette versjonen i `module-info.class`.

Kildekodingen er UTF-8 som standard. `-encoding navn` gjelder også kilder funnet på kildesøkestien og i JAR-er. Ravac støtter UTF-8, UTF-16, UTF-16BE, UTF-16LE, US-ASCII, ISO-8859-1 og Windows-1252.

Java-identifikatorer følger tegntabellen i JDK 21. For eksempel er `€pris` et gyldig feltnavn, og `a\u200db` og `ab` betegner samme variabel. En uparret UTF-16-surrogatkode kan brukes i en `char`-literal. I strengliteraler og tekstblokker gir den fortsatt en kompileringsfeil.

Ravac inkluderer kildefilnavn og linjenumre som standard. Bruk `-g` for lokale variabler og generiske signaturer, `-g:vars,lines,source` for å velge opplysninger, eller `-g:none` for å slå dem av.

`-Xlint:cast` varsler om overflødige casts. `-Xlint:overrides` varsler når en klasse overstyrer `equals` uten en egen eller arvet `hashCode`, og når metoder endrer mellom array og varargs ved overstyring. `-Xlint:lossy-conversions` varsler om sammensatte tilordninger med mulig tap av presisjon, og `-Xlint:auxiliaryclass` om hjelpeklasser brukt utenfor sin egen kildefil.

Som javac forkorter ravac feil om metodekall som ikke passer, til en feil ved argumentet. `-Xdiags:verbose` viser full forklaring. Med `-XDrawDiagnostics` er full forklaring standard.

Fra kildeversjon 9 varsler ravac når en deklarasjon har Javadoc-taggen `@deprecated` uten annotasjonen `@Deprecated`. Bruk `-Xlint:dep-ann` for å aktivere varselet på Java 8, eller `@SuppressWarnings("dep-ann")` for å dempe det lokalt.

Med `-Xlint:unchecked` viser ravac kildeposisjoner for blant annet ukontrollerte typekonverteringer, kall på råtyper og generiske varargs. `@SuppressWarnings("unchecked")` demper dem i deklarasjonen. `-Werror` gjør advarsler til kompileringsfeil. `-nowarn` og `-Xlint:none` demper valgfrie advarsler. `-Xmaxerrs N` og `-Xmaxwarns N` begrenser antall viste feil og advarsler (standard 100 per kategori, 0 viser alle).

Bruk `-parameters` når rammeverk leser parameternavn via refleksjon.

## Maven

maven-compiler-plugin kan kjøre ravac som ekstern kompilator. Det krever ingen egen plugin:

```sh
mvn compile -Dmaven.compiler.fork=true -Dmaven.compiler.executable=/sti/til/ravac
```

Valgene kan også settes som `<fork>` og `<executable>` i pom-en. Pluginen spør først etter versjonen med `-version`, og ravac svarer `javac <JDK-versjon> (ravac <versjon>)`. Feil og advarsler skrives i javacs format, `fil:linje: error: melding` med kildelinje og markør, så Maven viser dem med fil og posisjon. Feil uten kildeposisjon starter med `error: ravac:`. `-XDrawDiagnostics` og `--diags=layout=…` virker som før.

Uten `-XDrawDiagnostics` stopper ravac fortsatt kompileringen av en klasse ved første typefeil i en metodekropp, så javac kan vise flere feil enn ravac.

## Annotasjonsprosessorer

`-processor navn` velger prosessorer. Med `--processor-path katalog-eller-jar` eller `-proc:full` kan ravac også finne dem via `META-INF/services/javax.annotation.processing.Processor`. Uten egen prosessorsti brukes classpath. `-Akey=value` sender valg til prosessoren. `-s katalog` velger hvor genererte Java-kilder skrives.

Ved eksplisitt annotasjonsbehandling starter ravac en JVM fra `JAVA_HOME` eller `PATH`. Prosessorene bruker JDK-ens JSR 269-implementasjon og språkmodell. Ravac kompilerer deretter de opprinnelige og genererte Java-kildene. `-proc:only` avslutter etter prosessorrundene. Vanlige bygg kjører i Rust.

`-Xplugin:navn` slår opp javac-plugins med JDK-ens `ServiceLoader`. Kjøring av en funnet plugin krever en `JavacTask`, som ravac foreløpig mangler.

## Verifisering

Kjør `cargo test` med JDK 21 eller nyere på `PATH`, eller sett `JAVA_HOME`. Integrasjonstesten sammenligner standardutdata med `javac --release 21`, kjører begge programmene med `java -Xverify:all` og prøver begge rekkefølger på kildefilene.

Oppbygningen av kompilatoren er beskrevet i [ARCHITECTURE.md](ARCHITECTURE.md).

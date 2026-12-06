# Arkitektur

Ravac er ett Rust-crate som leser Java-kilder og skriver klassefiler. Dette notatet beskriver flyten slik den er i dag, hva som er kjente svakheter, og hvilken struktur koden skal flyttes mot.

## Flyt i dag

1. **Flagg og oppsett** (`main.rs`, `versions.rs`, `phases.rs`). `run` tolker kommandolinjen og bygger `classpath::Libraries` for JDK-en og classpath.
2. **Lesing og tokenisering** (`encoding.rs`, `syntax/unicode.rs`, `syntax.rs`). Kildefilene dekodes og tokeniseres, parallelt fra 64 filer. Et token er `(offset, &str)`. Tokenlisten til en fil ligger i egne `mmap`-sider (`syntax/words.rs`) og gis tilbake til systemet når filen er parset; mimalloc bruker ikke frigjorte mellomstore blokker om igjen til syntakstreets små.
3. **Parsing** (`syntax.rs`, `syntax/`). `Parser` bygger `Class`, `Method`, `Stmt` og `Expr`. Parseren slår opp typenavn underveis via `Lookup` og `Imports`, og senker enum, record og lokale klasser til syntetiske medlemmer og setninger. Syntaksfeil meldes posisjonert med javacs nøkler, og i blokker fortsetter parseren etter feil slik `JavacParser` gjør (`skip`, `doRecover`).
4. **Klassetabell** (`classpath.rs`, `classpath/`). `Classes` samler kildeklassene og laster klassefiler lat fra kataloger, JAR-er, `jmods` og `ct.sym`. Åpningen av en JAR beholder bare pakkene med klasser; navn og oppføringer leses første gang noe slås opp i den (`classpath/archive.rs`). Kildeklasser og innleste klasser deler typen `syntax::Class`.
5. **Kompilering av klasser** (`compile.rs`, `compile/`). `compile::compile` tar én klasse om gangen. Bygg fra 32 filer forker barn som kompilerer hver sin del av filene fra et COW-øyeblikksbilde (`parallel.rs`); filer med diagnoser kompileres på nytt i forelderen. `Context` typesjekker, gjør flytanalyse og skriver bytekode til `classfile::Code` i samme gjennomgang. Lambdaer og overlastvalg avgjøres ved spekulativ kompilering (`compile/probes.rs`). Generisk inferens gjøres av en JLS 18-løser i `compile/infer.rs`, med den eldre inferensen i `compile/generics.rs` som reserve der løseren gir opp.
6. **Koding og skriving** (`classfile.rs`, `classfile/`, `output.rs`). Konstantpool, stack map-rammer og attributter kodes. Klassefilene skrives til midlertidige filer og publiseres samlet.

### Utsatte metodekropper

Når bygget ventelig forkes, hopper parseren over metode- og konstruktørkropper (`Source::defer_bodies`), slik at forelderen parser mindre før fork. Det samme gjelder serielle bygg fra 32 filer (`parallel::defers`), som da holder kroppene til én fil om gangen i minnet. `Parser::deferrable_body` ser på tokenene og utsetter bare kropper uten klasser, annotasjoner, `assert`, `_` og `&`, utenfor lokale og anonyme klasser og ikke i enum-konstruktører. Parseren lagrer tilstanden ved kroppen i en `DeferredBody`, og metoden får en tom `syntax::Body`.

Rett før en fil kompileres, fyller `Reparse::fill_bodies` (`main.rs`) inn kroppene: `Source::for_bodies` tokeniserer bare kroppene, og `Source::parse_bodies` parser dem fra den lagrede tilstanden. Det skjer i barnet, eller i forelderen for filer den kompilerer selv. Seriell kjøring koder klassene, sender klassefilene til en skrivetråd og frigjør kroppene når en fil er ferdig og ikke har meldt noe (`EarlyOutputs`, `Streaming`). Feiler bygget, fjernes filene igjen, og en faseplan fra Lower-feil starter bygget på nytt. Gir en kropp noe annet enn setninger og posisjoner for kall- og typeargumenter (feil, varsler utenom typebruk, nye klasser), regnes filen som skitten i barnet. I forelderen avbrytes bygget og startes på nytt uten utsettelse. Det samme skjer når kompileringen stopper før kroppene, for eksempel ved feil i deklarasjonene eller når den likevel ikke forker, og når en ufylt kropp leses (panikken `UnfilledBody`). Diagnoser holdes tilbake til bygget er ferdig (`console::hold`), så en omstart ikke har skrevet noe.

Med utsatte kropper valideres deklarasjonsannotasjonene (`annotation::attribute` og `annotation::check`) i forelderen etter fork, mens barna kompilerer. Melder valideringen noe, eller endrer den `noise()`, startes bygget på nytt uten utsettelse, og da valideres de før fork som ellers.

Svakheter:

- Et bygg med feil eller varsler fra kroppene parses to ganger. Forelderens del av parsingen gjøres på nytt.
- Utsettelsen er av ved `-XDrawDiagnostics`, lint utover standard, annotasjonsprosessering, moduler, kildenivå under 14 og flere andre valg (`defer` i `compile_sources`). Disse byggene parser alt i forelderen som før.
- Kode som leser `Method::body` før kroppsløkken, gir omstart eller tapte barn i stedet for en feil. Det koster tid, men gir riktig resultat.
- `RAVAC_DEFER=0` slår av utsettelsen.

Ved siden av hovedflyten:

- `diagnostics.rs` formaterer javac-kompatible meldinger. `lint.rs` og `lint/` håndterer `-Xlint`-kategorier.
- `processing.rs` starter en JVM for annotasjonsprosessorer og kompilerer deretter de genererte kildene.
- `phases/schedule.rs` gjenskaper javacs faserekkefølge for `--should-stop` og kompileringspolicy.
- `annotation.rs`, `constant.rs` og `signature.rs` er delt mellom parser, klassetabell og kodegenerering.

## Invarianter

- Utdata skal være byteidentisk med javac der det lar seg gjøre, og alltid passere `java -Xverify:all`.
- Feilmeldinger følger rekkefølgen på kildefilene i argumentlisten, også når lesingen er parallell.

## Kjente svakheter

- Typesjekk, flytanalyse og kodegenerering er ikke adskilte pass. Et uttrykk kan ikke typesjekkes uten å generere kode.
- Navn og typer er eide strenger (`Type::Object(String)`). Det finnes ingen internering.
- `Class` og `Classes` bruker `Rc` og `RefCell`, så parsing og hierarki går på én tråd, og kropper parallelliseres med fork i stedet for tråder. Alt forelderen leser etter kroppsløkken må derfor telles som «støy» (`noise()`), ellers går det tapt i barna.
- Feil er `Result<T, String>` med en egen kanal for posisjonerte diagnoser (`BodyDiagnostic`).
- Flere funksjoner er svært lange: `Parser::members`, `compile_sources`, `Parser::expression`, `Context::statement`.

## Målbilde

Rekkefølgen under er valgt slik at hvert steg gjør det neste mindre.

1. Mekanisk oppdeling: lexer, tre, typer og parser i egne moduler, flaggmodul og driver ut av `main.rs`.
2. Én diagnostikktype med nøkkel, posisjon og argumenter.
3. Internerte symboler og typer. Egne typer for kildeklasser og innleste klasser bak et felles oppslag.
4. Ren parser uten navneoppslag. Navneløsning og senking som egne steg.
5. Typesjekk, flytanalyse og kodegenerering som egne pass over et typet tre.
6. Trådsikker klassetabell og parallell kompilering av metodekropper.

## Tester og målinger

- `tests/` har integrasjonstester som sammenligner med javac på JVM-en. Nye tester legges i egne filer per tema og bruker `tests/common/mod.rs`.
- `bench/openjdk_jtreg.py` kjører OpenJDKs javac-tester. `bench/openjdk-21-passed.txt` lister testene som består, slik at `git diff` viser regresjoner. Den oppdateres bare på `main`.
- `bench/README.md` beskriver ytelsesmålingene. `cargo build --profile profiling` gir et release-bygg med symboler.
- `tools/` har versjonerte hjelpeskript. Nedlastinger og kjøringer hører hjemme i `work/`, som er ignorert av Git, ikke i `target/`.

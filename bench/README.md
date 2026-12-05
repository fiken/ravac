# Referansemåling for ravac

Referansen er Digdirs Java 21-modul `commons-asic`, låst til commit `811da8c5` (tagg `1.0.2`). Den har 34 håndskrevne produksjonsfiler, 98 JAXB-genererte filer, 13 JAR-er på kompilatorens classpath og 48 tester. Den håndskrevne koden bruker blant annet arv, generics, overlastede metoder, lambdaer, metodereferanser og try-with-resources. Den høye andelen generert kode gjør modulen særlig relevant for biblioteker som bygger på XML-skjemaer. [Kildekode](https://github.com/felleslosninger/efm-asic/tree/811da8c5acea362ee457131fd8866332ba0e2d64)

## Kjøring

Bruk Python 3.9+, Git, JDK 21, Maven og Maven Daemon (`mvnd`). Sett `JAVA_HOME` til JDK-en og legg `mvn` og `mvnd` på `PATH`. En eksisterende lokal klon som inneholder revisjonen kan brukes direkte. [Maven og Maven Daemon](https://maven.apache.org/download.cgi)

```sh
git clone https://github.com/felleslosninger/efm-asic.git ../efm-asic
python3 bench/compile.py ../efm-asic --output resultat.json
```

Skriptet sjekker ut den låste revisjonen i en midlertidig klon. Før målingen kjøres testene og Maven henter avhengighetene. Deretter kjører alle bygg offline. For en rask funksjonssjekk, bruk `--warmups 1 --runs 1`.

## Hva måles?

Hver runde kjører direkte `javac`, vanlig `mvn compile` med ny JVM og `mvnd compile` med samme JVM gjennom hele målingen. Klokketiden inkluderer prosessoppstart og slutter når kommandoen returnerer. Kildeendringer og kontroll av resultatet skjer utenfor tidtakingen.

| Scenario | Arbeid |
|---|---|
| `javac.clean` | Ny kompilatorprosess med `--release 21 -g -encoding UTF-8`. Alle 132 Java-filer og modulens compile-classpath er klare før start. Utmappen er tom. |
| `clean` | Maven starter med slettet `target/`, genererer JAXB-kildene og kompilerer modulen. |
| `noop` | Kjør samme Maven-kommando direkte etter fullført bygg. Skriptet sjekker at Maven hopper over kompileringen. |
| `body` | Endre kroppen i `MimeType.toString()` og bygg på nytt. Skriptet sjekker at klassefilens innhold endrer seg. |
| `signature` | Legg til en varargs-parameter i `SignatureMethod.getMessageDigestAlgorithm()`. De fire eksisterende kallstedene er fortsatt gyldig kildekode, men trenger ny bytekode. Skriptet sjekker alle fire. |

Direkte `javac` får hele kildelisten. Maven avgjør selv hva som må kompileres i ombyggingsscenariene. «Ren» gjelder byggeutdata. Filsystemcachen er varm. Standardkjøringen forkaster tre oppvarmingsrunder og rapporterer median og p95 (nærmeste rang) fra 20 runder. JSON inneholder enkeltmålingene i millisekunder, antall kompilerte filer og verktøyversjoner.

## Referanse 2. desember 2026

Apple M5 Max, macOS 27.2.1, Oracle JDK 21. Vanlig Maven var 3.9.11. Maven Daemon 1.0.6 brukte medfølgende Maven 3.9.16.

| Klokketid i ms (median / p95) | Rent bygg | Uten endring | Metodekropp | Signatur |
|---|---:|---:|---:|---:|
| `javac` direkte | 770 / 882 | – | – | – |
| `mvn compile` | 1 843 / 2 178 | 834 / 1 034 | 1 528 / 1 714 | 1 505 / 1 796 |
| `mvnd compile`, varm | 292 / 352 | 124 / 143 | 247 / 303 | 247 / 340 |

Begge Maven-variantene rekompilerte alle 132 filer ved begge kodeendringene. En halvering av medianen for varm bygging etter metodeendring tilsvarer rundt 123 ms på denne maskinen. [Råmålinger](baseline.json)

## Fullt produksjonsbygg med ravac

Kjør `cargo build --release` og `python3 bench/verify_commons.py ../efm-asic` med JDK 21. Maven genererer JAXB-kildene i en midlertidig klon. Ravac bygger alle håndskrevne og genererte produksjonsfiler i én prosess med bare eksterne avhengigheter på classpath. Maven kompilerer deretter testkildene med javac og kjører testsuiten med `-Xverify:all`.

## OpenJDKs javac-tester

Kjør jtreg i `othervm`-modus med JDK 21 og release-bygget av ravac. Kommandoene henter den offisielle JDK 21-utgivelsen, inkludert bibliotekene og gruppedefinisjonene som jtreg trenger. Sett `JAVA_HOME` til JDK 21 og velg en ny resultatmappe for hver kjøring. [OpenJDKs testkilder](https://github.com/openjdk/jdk/tree/890adb6410dab4606a4f26a942aed02fb2f55387/test/langtools/tools/javac)

```sh
cargo build --release
git clone --filter=blob:none --depth=1 --single-branch --branch jdk-21+35 --sparse https://github.com/openjdk/jdk.git target/openjdk-21
git -C target/openjdk-21 sparse-checkout set test/langtools test/jtreg-ext test/lib \
  src/java.base/share/classes src/java.compiler/share/classes
curl -fL 'https://builds.shipilev.net/jtreg/jtreg-7.3.1+1.zip' -o target/jtreg-7.3.1.zip
unzip -q target/jtreg-7.3.1.zip -d target/jtreg-7.3.1
python3 bench/openjdk_jtreg.py target/openjdk-21 target/openjdk-javac-21-ga \
  --jtreg target/jtreg-7.3.1/jtreg/lib/jtreg.jar --jobs 8
```

Skriptet lager en lokal JDK-visning med ravac som ekstern `bin/javac`. Jtreg tolker testdirektivene, kjører Java-programmene og sammenligner forventet diagnostikk. JDK-ens javac bygger jtregs oppstartskode. Tester som kaller kompilator-API-et inne i JVM-en bruker fortsatt JDK-implementasjonen.

Adapteren sender jtregs kildefiler, søkestier og kompilatorflagg til ravac. Den videresender også JVM-flagg ved eksplisitt annotasjonsbehandling. JDK-ens JSR 269-motor kjører prosessorrundene. Ved full kompilering bygger ravac deretter kildefilene, inkludert de prosessorene genererte. Med `-XDrawDiagnostics` skriver ravac blant annet kildeposisjon og javac-feilkode ved inkompatible tildelinger, returer, typekonverteringer og sykliske annotasjonselementer. Jtreg rapporterer ukjente kommandolinjevalg som feil også ved `@compile/fail`. Uten en referansefil kan en negativ test bestå med en annen avslagsgrunn enn javac.

Resultatmappen inneholder `report/html/report.html`, `report/text/summary.txt`, en `.jtr` per test i `work/`, adapterens kallogg `calls.jsonl` og `summary.json`. Feltet `with_ravac_call` teller tester med minst ett registrert ravac-kall per utfall. Jtreg returnerer en feilkode når testsuiten har avvik. Bruk `--run-ignored` for å kjøre tester merket `@ignore`.

Med ravac `ef721c0` besto alle 3 747 aktive OpenJDK 21-tester og alle 884 Cargo-tester på JDK 21. Ni jtreg-tester var merket `@ignore`. [Resultat for OpenJDK 21](openjdk-21-javac.json)

Alle 3 931 aktive javac-tester i OpenJDK 25 GA besto 5. desember 2026, opp fra 3 893. Av disse hadde 3 916 minst ett registrert ravac-kall. Standardkjøringen rapporterte fire `Test ignored`. Én ekstra variant av `T7142086` krever en debug-JVM. Varianten for release-JVM besto. Bruk `jdk-25-ga`, JDK 25 og jtreg 7.5.1 i oppsettet over. Ta også med `make/langtools/src/classes/build/tools/symbolgenerator` i sparse-checkout. [Resultat for OpenJDK 25](openjdk-25-javac.json)

Ved separat kjøring av de fire OpenJDK 25-testene merket `@ignore` besto `Paths/AbsolutePathTest` og `referenceinfos/Lambda` med både ravac og javac. `referenceinfos/NestedTypes` bruker JDK-ens kompilator-API, og 36 av 376 deltester feilet med begge. I `warnings/suppress/TypeAnnotations` viser referansefilen til linje 12 for en annotasjon som står på linje 17. Begge kompilatorene rapporterte linje 17.

Med ravac `c176f58` bestod 3 366 av 3 756 tester fra OpenJDK 21 GA, 24 flere enn sist. Alle tidligere beståtte tester bestod igjen. 362 fikk `Failed` og 28 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 3 351. Ni tester merket `@ignore` inngår i `Error`. Ravac skriver `EnclosingMethod` og linjetabeller som javac, og melder referanser før superkonstruktøren og kvalifisert `new` som javac.

Med ravac `ed85cfe` bestod 3 342 av 3 756 tester fra OpenJDK 21 GA, 32 flere enn sist. Alle tidligere beståtte tester bestod igjen. 385 fikk `Failed` og 29 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 3 326. Ni tester merket `@ignore` inngår i `Error`. Unchecked-kall, anonym diamant og multicatch utledes som i javac, og metodereferanser kan ha annoterte og eksplisitte typeargumenter.

Med ravac `294f8d9` bestod 3 310 av 3 756 tester fra OpenJDK 21 GA, 13 flere enn sist. Alle tidligere beståtte tester bestod igjen. 417 fikk `Failed` og 29 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 3 294. Ni tester merket `@ignore` inngår i `Error`. Metodereferanser blir lambdaer der javac gjør det, `InnerClasses` ordnes som i javac, og feil i switch og recordmønstre meldes som i javac.

Med ravac `6a92904` bestod 3 297 av 3 756 tester fra OpenJDK 21 GA, 21 flere enn sist. Alle tidligere beståtte tester bestod igjen. 430 fikk `Failed` og 29 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 3 282. Ni tester merket `@ignore` inngår i `Error`. Metodereferanser løses med javacs to søk, og feilene meldes som i javac.

Med ravac `7673ca0` bestod 3 276 av 3 756 tester fra OpenJDK 21 GA, 20 flere enn sist. Alle tidligere beståtte tester bestod igjen. 451 fikk `Failed` og 29 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 3 261. Ni tester merket `@ignore` inngår i `Error`. Ravac sjekker `@FunctionalInterface`, tilgang til typer og omsluttende instans som javac, og `yield` virker gjennom opprydning i `try`.

Med ravac `4bc0269` bestod 3 256 av 3 756 tester fra OpenJDK 21 GA, 44 flere enn sist. Alle tidligere beståtte tester bestod igjen. 471 fikk `Failed` og 29 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 3 240. Ni tester merket `@ignore` inngår i `Error`. Lambdaer kan serialiseres, krysningskast og eksplisitte konstruktørtypeargumenter støttes, og diamantfeil meldes som i javac.

Med ravac `9baf69d` bestod 3 212 av 3 756 tester fra OpenJDK 21 GA, ni flere enn sist. Alle tidligere beståtte tester bestod igjen. 515 fikk `Failed` og 29 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 3 197. Ni tester merket `@ignore` inngår i `Error`. Metodefeil forkortes som i javac, og `-Xlint` har fått `lossy-conversions` og `auxiliaryclass`.

Med ravac `7726139` bestod 3 203 av 3 756 tester fra OpenJDK 21 GA, 35 flere enn sist. Alle tidligere beståtte tester bestod igjen. 524 fikk `Failed` og 29 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 3 187. Ni tester merket `@ignore` inngår i `Error`. Ravac melder nå mottakerfeil, `var`-, enum- og nøkkelordfeil, lambdaer uten mål og typevariabler der javac krever en klasse.

Med ravac `5a9f205` bestod 3 168 av 3 756 tester fra OpenJDK 21 GA, 16 flere enn sist. Alle tidligere beståtte tester bestod igjen. 559 fikk `Failed` og 29 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 3 152. Ni tester merket `@ignore` inngår i `Error`. Syntaksfeil meldes med posisjon, og parseren gjenoppretter som javacs.

Med ravac `4a708b9` bestod 3 152 av 3 756 tester fra OpenJDK 21 GA, 13 flere enn sist. Alle tidligere beståtte tester bestod igjen. 575 fikk `Failed` og 29 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 3 137. Ni tester merket `@ignore` inngår i `Error`. Indre, lokale og anonyme klasser får javacs klassefilform, og inferensløseren følger javacs typer for lambdaer og kall.

Med ravac `93f80f6` bestod 3 139 av 3 756 tester fra OpenJDK 21 GA, 22 flere enn sist. Alle tidligere beståtte tester bestod igjen. 588 fikk `Failed` og 29 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 3 123. Ni tester merket `@ignore` inngår i `Error`. Ravac rapporterer nå ugyldige operander, tvetydige felt, mottakerfeil og pakkeannotasjoner som javac.

Med ravac `f7aea7f` bestod 3 117 av 3 756 tester fra OpenJDK 21 GA, 106 flere enn sist. Alle tidligere beståtte tester bestod igjen. 610 fikk `Failed` og 29 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 3 102. Ni tester merket `@ignore` inngår i `Error`. Økningen kommer fra en JLS 18-inferensløser, attribuering av annotasjonsverdier, diagnostikk for mønstre og switch og bytekode i javacs form.

Med ravac `a073aeb` bestod 3 011 av 3 756 tester fra OpenJDK 21 GA, 83 flere enn sist. Alle tidligere beståtte tester bestod igjen. 716 fikk `Failed` og 29 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 2 996. Ni tester merket `@ignore` inngår i `Error`.

Med ravac `9ae858b` bestod 2 928 av 3 756 tester fra OpenJDK 21 GA, åtte flere enn sist. Alle tidligere beståtte tester bestod igjen. 710 fikk `Failed` og 118 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 2 913. Ni tester merket `@ignore` inngår i `Error`. Kjørt separat bestod én og åtte feilet.

Alle 43 tester i `TryWithResources` bestod. Ravac rapporterer hvor oppslaget feiler når et navn før et felt- eller metodekall mangler. Åtte referansetester fikk riktig diagnostikk, blant annet for ressurser utenfor gyldig virkeområde, statiske importer og switch-uttrykk. I 66 ekstra sammenligninger med javac 21 (standardinnstillinger og `--release 17`) var avslutningskode og rådiagnostikk identiske. Et ukjent navn som operand i addisjon kan fortsatt gi en følgefeil.

Med ravac `4ea03c6` bestod 2 920 av 3 756 tester fra OpenJDK 21 GA, tre flere enn sist. 718 fikk `Failed` og 118 fikk `Error`. Alle tidligere beståtte tester bestod igjen. Av 3 732 tester med registrert ravac-kall bestod 2 905. Ni tester merket `@ignore` inngår i `Error`. Kjørt separat bestod én og åtte feilet.

Med `-Xlint:try` varsler ravac om ubrukte ressurser, eksplisitte kall til ressursens `close()` og ressurstyper der `close()` kan kaste `InterruptedException`. 41 av 43 tester i `TryWithResources` bestod. De to gjenværende avvikene gjelder diagnostikk ved navneoppslag i `ResourceOutsideTry` og `TwrForVariable3`.

Med ravac `1bdc2ce` bestod 2 917 av 3 756 tester fra OpenJDK 21 GA, 18 flere enn sist. Alle tidligere beståtte tester bestod igjen. 718 fikk `Failed` og 121 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 2 902. Ni tester merket `@ignore` inngår i `Error`. Kjørt separat bestod én og åtte feilet.

Ravac rapporterer ugyldige ressurslister og navnekollisjoner i ressursdeklarasjoner, lokale variabler, `catch` og lambdaer. Når et kall arver flere abstrakte metodedeklarasjoner, sjekker ravac hvilke unntak alle de aktuelle deklarasjonene tillater. Dette gjelder også implisitte `close()`-kall. 17 varianter av ressurssyntaks og 36 kontroller av unntaksgrenser ga samme avslutningskode og diagnostikk som javac 21. Unntaksgrensene ble kontrollert med både kildekode og ferdigkompilerte grensesnitt.

Med ravac `5509b8e` bestod 2 899 av 3 756 tester fra OpenJDK 21 GA, 5 flere enn sist. Alle tidligere beståtte tester bestod igjen. 736 fikk `Failed` og 121 fikk `Error`. Av 3 731 tester med registrert ravac-kall bestod 2 883. Ni tester merket `@ignore` inngår i `Error`. Kjørt separat bestod én og åtte feilet.

Ravac kan pakke ut verdier fra typeparametre med en innpakningsklasse som øvre grense, blant annet i løkker, aritmetikk og metodekall. Referanselikhet følger reglene for lovlige typekonverteringer. `BoxedForeach` og `T6240565` ga samme utskrift som javac med full JVM-verifisering.

Med ravac `8e3ad20` bestod 2 894 av 3 756 tester fra OpenJDK 21 GA, 8 flere enn sist. Alle tidligere beståtte tester bestod igjen. 741 fikk `Failed` og 121 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 2 879. De ni testene merket `@ignore` inngår i `Error`. Kjørt separat bestod én og åtte feilet.

Ravac støtter bundne og ubundne metodereferanser på arrayer. `clone` beholder arraytypen, og en bundet referanse sjekker mottakeren for null når den opprettes. Ved `T::metode` søker ravac i typeparameterens øvre grenser. OpenJDKs `MethodReferenceArrayClone` og `IntersectionTypeReceiverTest` bestod også med full JVM-verifisering.

Med ravac `c788b03` bestod 2 886 av 3 756 tester fra OpenJDK 21 GA. 17 flere bestod, og alle som bestod sist, bestod igjen. 749 fikk `Failed` og 121 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 2 871. De ni testene merket `@ignore` inngår i `Error`. Kjørt separat bestod én og åtte feilet.

Ravac skiller mellom beskyttede superkonstruktører og vanlig objektopprettelse på tvers av pakker. Ved feil i overlastede kall og konstruktørreferanser viser diagnostikken også utilgjengelige kandidater. Alle 16 testene i `T8255968` bestod. I en sammenligning av 52 tilfeller ga ravac og javac 21 samme avslutningskode og standardfeil, både med kildefiler og ferdigkompilerte klasser.

Med ravac `37689e0` bestod 2 869 av 3 756 tester fra OpenJDK 21 GA. 6 flere bestod, og alle som bestod sist, bestod igjen. 766 fikk `Failed` og 121 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 2 854. De ni testene merket `@ignore` inngår i `Error`. Kjørt separat bestod én og åtte feilet.

Ravac godtar betingede uttrykk i `case` og `when`, og et enkelt komma i tomme tabellinitialiseringer, annotasjonstabeller og enumlister. To nye integrasjonstester kjørte klassefilene med JVM-verifisering og fikk samme utskrift som javac 21.

Med ravac `abac616` bestod 2 863 av 3 756 tester fra OpenJDK 21 GA, 15 flere enn sist. Alle tidligere beståtte tester bestod igjen. 772 fikk `Failed` og 121 fikk `Error`. Av 3 732 tester med et ravac-kall bestod 2 848. De ni testene merket `@ignore` inngår i `Error`. Kjørt separat bestod bare `AbsolutePathTest`.

Ravac viser hvilken metode eller konstruktør som avviser argumentene, og hvorfor. Feil ved uavhengige kall i samme metode kan rapporteres samlet. I 70 små sammenligninger med javac 21 var avslutningskode og standardfeil like. Åtte gyldige programmer med blant annet overlasting, lambdaer og konstruksjon av anonyme klasser ga samme resultat med JVM-verifisering. De ga også byteidentiske klassefiler med og uten `-XDrawDiagnostics` i ravac.

Med ravac `6c05678` bestod 2 848 av 3 756 tester fra OpenJDK 21 GA, 45 flere enn sist. Alle tidligere beståtte tester bestod igjen. 787 fikk `Failed` og 121 fikk `Error`. Av 3 732 tester med et ravac-kall bestod 2 833. De ni testene merket `@ignore` inngår i `Error`. Kjørt separat bestod bare `AbsolutePathTest`.

Navngitte lokale klasser kan nå lese variabler fra metoden som omslutter dem, også gjennom lambdaer, konstruktørreferanser og anonyme underklasser. Alle sju `LambdaCapture`-testene består. `Closure6` skriver `OK` med både ravac og javac. `SynthName2` gir samme tre feilmeldinger ved kollisjon mellom deklarerte og syntetiske felt.

Med ravac `afb0654` bestod 2 803 av 3 756 tester fra OpenJDK 21 GA. 832 fikk `Failed` og 121 fikk `Error`. Alle de 2 786 som bestod sist, bestod igjen. Av 3 732 tester som kalte ravac, bestod 2 788. De ni testene merket `@ignore` inngår i `Error`. Kjørt separat bestod én.

17 tester som tidligere stoppet på kommandolinjevalg, bestod med støtte for `-XDcompilePolicy` og `-XDverboseCompilePolicy`. Med `simple` behandler ravac alle toppnivåklasser samlet, med `byfile` én kildefil om gangen og med `bytodo` én toppnivåklasse om gangen. Med eksplisitt policy kan ferdige grupper skrive klassefiler før en senere gruppe feiler. Ordinære bygg bevarer tidligere klassefiler ved typefeil.

I 101 sammenligninger med javac 21 samsvarte avslutningskode, standardfeil og settet av skrevne klassefiler. Et eksempel med to kildefiler kjørte med `-Xverify:all` og ga `8` med alle tre policyene og javac. Et gjenstående avvik er `lambda/LambdaCapture02`, der en navngitt lokal klasse leser en variabel fra metoden som omslutter den.

Med ravac `e97432d` bestod 2 786 av 3 756 tester fra OpenJDK 21 GA. 832 fikk `Failed` og 138 fikk `Error`. Av 3 732 tester som kalte ravac, bestod 2 771. De ni testene merket `@ignore` inngår i `Error`. Kjørt separat bestod bare `AbsolutePathTest`.

Åtte flere tester bestod. Alle de 2 778 som bestod sist, bestod igjen. Begge `Compatibility`-testene finner nå den nestede klassen `Test.Y`. `T6569404c` kompilerer og kjører en indre klasse som arver fra en typeparameters medlemsklasse. Ravac kontrollerer også typeargumenter i generiske grenser og supertyper. I 26 små sammenligninger med javac 21 var alle avslutningskodene like. Diagnostikken samsvarte i 25. Ved en duplisert typeparameter stopper ravac etter første feil.

Med ravac `d89e8e9` bestod 2 778 av 3 756 tester fra OpenJDK 21 GA. 840 fikk `Failed` og 138 fikk `Error`. Alle de 2 774 som bestod forrige gang, bestod igjen. Av 3 732 tester med et registrert ravac-kall bestod 2 763. De ni testene merket `@ignore` inngår i `Error`. Kjørt separat bestod én.

De fire nye beståtte testene var `capture/T6594284`, `generics/typevars/6968793/T6968793`, `patterns/Reifiable` og `patterns/ReifiableOld`. Ravac kontrollerer nå øvre og nedre grenser for wildcard-argumenter og peker på det ugyldige argumentet. I 154 sammenligninger med javac 21 samsvarte avslutningskode og rådiagnostikk. I `generics/typevars/5060485/Compatibility` binder ravac fremdeles `Y` til den ytre typeparameteren der javac velger den nestede klassen `Test.Y`.

Med ravac `c7e0074` bestod 2 774 av 3 756 tester fra OpenJDK 21 GA. 844 fikk `Failed` og 138 fikk `Error`. Alle de 2 763 som bestod forrige gang, bestod igjen. Av 3 732 tester med et registrert ravac-kall bestod 2 759. De ni testene merket `@ignore` inngår i `Error`. Kjørt separat bestod én.

11 flere tester bestod, blant dem `T8312163`, `patterns/Domination` og `patterns/NestedDeconstructionPattern`. Ravac sjekker om en tidligere gren dekker et senere record-mønster, og om grenene til sammen dekker alle kombinasjoner av komponenttypene. I 56 sammenligninger med javac 21 samsvarte avslutningskode og rådiagnostikk. `patterns/Reifiable` feiler fortsatt når et typeargument bryter en generisk grense.

Med ravac `d60375d` bestod 2 763 av 3 756 tester fra OpenJDK 21 GA. 855 fikk `Failed` og 138 fikk `Error`. Alle de 2 750 som bestod forrige gang, bestod igjen. Av 3 732 tester med et registrert ravac-kall bestod 2 748. Av de ni testene merket `@ignore` bestod én i en separat kjøring.

13 flere tester bestod, blant dem `patterns/Unnamed` og `unnamedclass/NestedEnum`. Med `--enable-preview --release 21` merker ravac klassefilene fra kildefiler som bruker navnløse klasser eller variabler med versjon 65.65535. Ordinære kildefiler får 65.0 i samme kompilering. Ravac kontrollerer også preview-klassefiler på classpath. Tre lambdatester som tidligere feilet, bestod med den nye parameterparsingen. I 70 separate sammenligninger med javac 21 samsvarte alle avslutningskodene. 63 hadde også identisk rådiagnostikk. For `instanceof String _` ga javac to preview-varsler på samme posisjon. For `case C(_)` plasserte javac varselet på den påfølgende parentesen.

Med ravac `ca4774f` bestod 2 750 av 3 756 tester fra OpenJDK 21 GA. 854 fikk `Failed` og 152 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 2 735. Alle de 2 724 som bestod forrige gang, bestod igjen. Av de ni testene merket `@ignore` bestod én ved separat kjøring.

26 flere tester bestod, blant dem `warnings/DivZero`, `warnings/FallThrough` og `warnings/Finally`. Ravac støtter nå `-Xlint` og `-Xlint:all` for de implementerte varselkategoriene. Tre tester gikk fra ukjent flagg til avvik i kompileringen. To mangler varsler om overlastede metoder og synkronisering på verdibaserte klasser. Den tredje får avvik i teksten for en foreldet generisk konstruktør.

Med ravac `7e80a7a` bestod 2 724 av 3 756 tester fra OpenJDK 21 GA. 852 fikk `Failed` og 180 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 2 709. Alle de 2 695 som bestod med `736f319`, bestod igjen. De ni `@ignore`-testene inngår i hovedkjøringens `Error`. Kjørt separat bestod én og åtte fikk `Failed`.

29 flere tester bestod. Ravac rapporterer bruk og overstyring av foreldede API-er fra kildekode og klassefiler. Alle seks testene i `depOverrides` bestod. I `mandatoryWarnings/deprecated/Test` og `warnings/suppress/T6480588` avviker fortsatt varselrekkefølgen. `T6394563` kommer nå til en senere kompilering som stopper på `-Xlint`.

Med ravac `736f319` bestod 2 695 av 3 756 tester fra OpenJDK 21 GA. 857 fikk `Failed` og 204 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 2 680. Ni `@ignore`-tester inngår i hovedkjøringens `Error`. Kjørt separat bestod én, sju fikk `Failed` og én fikk `Error`.

Alle tolv tester i `generics/rare` bestod. Fem av dem feilet med `8dc99f6`. Alle tidligere beståtte tester bestod igjen. Ravac sjekker nå typeargumentene til en indre klasse mot typen til den omsluttende instansen, også ved arv. I `generics/diamond/neg/Neg05` avviker diagnostikken fortsatt ved anonym klasse med kvalifisert konstruktørkall.

Ravac og javac 21 ga identisk rådiagnostikk og avslutningskode i 341 sammenligninger. JVM-verifisering og refleksjon ga like typer for 104 felt og samme resultat for alle 35 gyldige konstruktøreksempler.

Med ravac `8dc99f6` kjørte jtreg 3 756 tester fra OpenJDK 21 GA. 2 690 bestod, 862 fikk `Failed` og 204 fikk `Error`. Alle 2 681 som bestod med `fe39c4c`, bestod igjen. Av 3 732 tester med registrert ravac-kall bestod 2 675. Ni `@ignore`-tester inngår i hovedkjøringens `Error`. Kjørt separat bestod én, sju fikk `Failed` og én fikk `Error`.

Ni flere tester bestod. Ravac avviser ugyldige feltreferanser i initialiseringsblokker og nøstede lambdaer, og kompilerer gyldige lokale tildelinger som `int j = (j = 4);`. `T6425594` får både forventet advarsel og feil. Ravac kompilerer også driveren til `JavacParserTest`. Driverens parserkall går gjennom JDKs kompilator-API.

I 506 sammenligninger av feltreferanser og 36 sammenligninger av varselflagg ga ravac og javac 21 identisk rådiagnostikk og avslutningskode. I 46 sammenligninger av lokale deklarasjoner samsvarte alle avslutningskoder. Fire feilmeldinger avvek da en lambda deklarerte en lokal variabel med samme navn som den ytre. Alle ti gyldige programmer ga samme utskrift med JVM-verifisering.

Med ravac `fe39c4c` kjørte jtreg 3 756 tester fra OpenJDK 21 GA. 2 681 bestod, 870 fikk `Failed` og 205 fikk `Error`. Av 3 732 tester med registrert ravac-kall bestod 2 666. Ni `@ignore`-tester inngår i hovedkjøringens `Error`. Kjørt separat bestod én, sju fikk `Failed` og én fikk `Error`.

Alle 2 669 som bestod med `22060b8`, bestod igjen. Tolv flere tester bestod etter retting av flytanalysen for lokale variabler brukt i lambdaer, anonyme klasser og `try`-ressurser. Elleve fikk forventet diagnostikk. Ravac avviste også ett program som tidligere ble godkjent.

Ravac og javac 21 ga identisk rådiagnostikk og avslutningskode i 420 varianter med lambdaer og anonyme klasser. I faseprøven med 20 programmer og seks kombinasjoner av flagg samsvarte alle 120 avslutningskoder og alle 60 sammenligninger med `-XDrawDiagnostics`. Et kjent avvik er `final Runnable r = () -> System.out.println(r);`. Javac melder at den lokale variabelen mangler verdi. Ravac søker etter et felt og kan godkjenne programmet hvis klassen har et felt med samme navn.

Med ravac `22060b8` kjørte jtreg 3 756 tester fra OpenJDK 21 GA. 2 669 bestod, 882 fikk `Failed` og 205 fikk `Error`. Alle 2 647 som bestod med `d613de2`, bestod igjen. Av 3 732 tester med registrert ravac-kall bestod 2 654. Av ni `@ignore`-tester kjørt separat bestod én, sju fikk `Failed` og én fikk `Error`.

22 flere tester bestod. Blant dem er 14 av 15 `FailOver`-tester og `ClassBlockExitsErrors`, som krever både typefeil og flytfeil for tre initialiseringsblokker. I `FailOver02` rapporterer ravac feil om et unntak fra implisitt `close()` på en klasse som mangler implementasjonen. 20 tester som før stoppet på kommandolinjen, kom videre og fikk `Failed`.

Ni programmer med seks kombinasjoner av fasevalg ga samme diagnostikk som javac 21 i alle 54 kjøringer. Begge kompilatorene godkjente type- og flytanalysen av en metode med 20 000 tildelinger, og avviste den ved full kompilering fordi bytekoden ble for stor. En bredere prøve med 20 programmer viste tre avvik ved stopp etter typekontroll. Ravac sjekket tildeling til en `final`-parameter og to tilfeller av endring av en lokal variabel brukt i en lambda tidligere enn javac.

Med ravac `d613de2` kjørte jtreg 3 756 tester fra OpenJDK 21 GA. 2 647 bestod, 865 fikk `Failed` og 244 fikk `Error`. Alle 2 637 som bestod med `766b715`, bestod igjen. Av 3 732 tester med registrert ravac-kall bestod 2 632. De ni `@ignore`-testene er med i hovedkjøringens `Error`. Kjørt separat bestod én, sju fikk `Failed` og én fikk `Error`.

Ti flere tester bestod. Ravac avviser sju tidligere godtatte programmer med ugyldige importer. Tre tester med kolliderende typenavn får nå forventet diagnostikk. Importer kontrolleres også i filer uten klassedeklarasjoner.

I 106 importeksempler ga ravac og javac 21 samme avslutningskode. I 103 var også diagnostikken identisk. De tre avvikene gjelder en privat nøstet type som importeres via en underklasse. Javac melder om privat tilgang, ravac om ukjent type.

Med ravac `766b715` kjørte jtreg 3 756 tester fra OpenJDK 21 GA. 2 637 bestod, 875 fikk `Failed` og 244 fikk `Error`. Alle 2 630 som bestod med `a091887`, bestod igjen. Av 3 731 tester med registrert ravac-kall bestod 2 621. Av ni `@ignore`-tester kjørt separat bestod én, sju fikk `Failed` og én fikk `Error`.

Sju nye tester bestod, blant dem `T6342411`, som bruker refleksjon til å kalle en offentlig metode arvet fra en pakkeprivat superklasse. Ravac genererer en syntetisk brometode på den offentlige underklassen. Brometoder beholder metode-, parameter- og typeannotasjoner fra implementasjonen. Ved overstyring med omordnede generiske typegrenser tilpasser ravac både argumenter og returverdi.

I 97 genererte klassehierarkier samsvarte metodene som refleksjon fant i 193 klasser med javac, for både Java 8 og 21. `BridgeShouldHaveNoInteriorAnnotationsTest` feiler fortsatt. Begge metodene har forventet returtypeannotasjon, og bare originalmetoden har annotasjoner på cast og lokal variabel. Testen forventer også konstanttabellindeks 120 og startposisjon 5 for variabelen. Ravac bruker 13 og 6.

Med ravac `a091887` kjørte jtreg 3 756 tester fra OpenJDK 21 GA. 2 630 bestod, 882 fikk `Failed` og 244 fikk `Error`. Alle 2 625 som bestod med `bfef301`, bestod igjen. Av 3 732 tester med registrert ravac-kall bestod 2 615. Av ni `@ignore`-tester kjørt separat bestod én, sju fikk `Failed` og én fikk `Error`.

Fem nye tester bestod. Fire dekker `-Xlint:dep-ann`, og `processing/model/util/deprecation/TestDeprecation.java` kontrollerer at en annotasjonsprosessor kan lese foreldede deklarasjoner. Med 315 varianter av kommentarer og seks kombinasjoner av kompilatorflagg ga ravac og javac 21 identisk diagnostikk og avslutningskode. Javac ga også samme fem varsler om foreldede API-er ved kompilering mot klassefilene fra begge.

Den 4. desember 2026 kjørte jtreg 3 756 tester fra OpenJDK 21 GA med ravac `bfef301`. 2 625 bestod, 883 fikk `Failed` og 248 fikk `Error`. Alle 2 619 som bestod med `531d289`, bestod igjen. Alle fem tester i `StringConcat/` bestod, sammen med `parser/8134007/T8134007`. Av 3 732 tester med registrert ravac-kall bestod 2 610. Av ni `@ignore`-tester kjørt separat bestod én, sju fikk `Failed` og én fikk `Error`.

Med `bfef301` bruker ravac `StringConcatFactory.makeConcatWithConstants` fra målversjon 9. Tekst og tallkonstanter kan ligge i oppskriften for kallet. Objekter med egen `toString()` konverteres før neste operand evalueres. Lange uttrykk deles opp for å holde hvert kall innenfor fabrikkens grense på 200 JVM-plasser. For målversjon 8 bruker ravac `StringBuilder`. Flaggene `-XDstringConcat=inline`, `indy` og `indyWithConstants` velger modus eksplisitt.

I 427 genererte uttrykk ga ravac og javac 21 samme utskrift, unntakstype og antall sideeffekter. Hvert uttrykk ble kjørt med to sett inngangsverdier i alle tre moduser. Begge kompilatorene avviste alle de øvrige 173 uttrykkene. En første testdriver med alle uttrykk i én løkke traff ravacs grense for 16-bits hopp i inline-modus. Sammenligningen brukte grupper på opptil 65 uttrykk. OpenJDKs `T8134007` traff tidligere JVM-grensen for metodestørrelse. Nå gir alle tre strengfeltene samme lengde og hashkode som med javac for både målversjon 8 og 21.

Med ravac `531d289` kjørte jtreg 3 756 tester fra OpenJDK 21 GA. 2 619 bestod, 884 fikk `Failed` og 253 fikk `Error`. Alle 2 609 som bestod med `a0fd0f4`, bestod igjen. Av 3 732 tester med registrert ravac-kall bestod 2 604. I 520 tester avvek utskriften fra referansefilen. 244 stoppet på kommandolinjevalg. Av ni `@ignore`-tester kjørt separat bestod én, sju fikk `Failed` og én fikk `Error`.

Med `531d289` styrer `-source` språkreglene og `-target` klassefilversjonen. Begge har standardverdi 21. Kompilering med `-source 8` kan bruke `List.of` fra installert JDK. `--release 8` avviser samme metode. Ravac velger syntetiske tilgangsmetoder, nestattributter og `ACC_STRICT` etter målversjonen.

I 234 kombinasjoner av versjonsvalg samsvarte avslutningskode, diagnostikk og klassefilversjon med javac 21. JVM-en verifiserte og kjørte alle 109 gyldige varianter med kall til en privat metode fra en indre klasse. En annotasjonsprosessor fikk forventet kildeversjon i 16 kjøringer med `-proc:only` og `-proc:full` på JDK 21 og 25.

Ti tester gikk fra `Error` til `Passed`. Tre gikk fra `Error` til `Failed`. `MinContextOpTest` mangler en forventet inferensfeil. `SyntheticClassTest` forventer en ekstra klasse for tilgang til en privat konstruktør med målversjon 10. I `NestedLambdasCastedTest` finnes alle fire typeannotasjoner på riktig instruksjonsposisjon. Testen forventer også javacs syntetiske metodenavn og konstanttabellindekser.

Med ravac `a0fd0f4` kjørte jtreg 3 756 tester fra OpenJDK 21 GA. 2 609 bestod, 881 fikk `Failed` og 266 fikk `Error`. Alle 2 594 som bestod med `ff47097`, bestod igjen. Av 3 732 tester med registrert ravac-kall bestod 2 594. I 519 tester avvek utskriften fra referansefilen. 257 stoppet på kommandolinjevalg. Av ni `@ignore`-tester kjørt separat bestod én, sju fikk `Failed` og én fikk `Error`.

De 15 nye omfatter `ConstantTypes`, som sammenligner strenger med `==`, og `EnumSwitchQualified`, som kjører en uttømmende `switch` over to enumtyper. Ravac bruker nå lokale `final`-konstanter ved sammenkjeding av strenger, innsnevring av heltall og i `case`-etiketter. Lambdaer og anonyme klasser kan bruke slike konstanter uten ekstra fangstfelt.

I 187 kombinasjoner av selektortype og `case`-konstant avviste begge kompilatorene de samme 135 med samme feilmeldinger. De 52 gyldige kombinasjonene ga identisk JVM-utskrift med `-Xverify:all`. I ytterligere 60 programmer med lokale variabler, lambdaer og anonyme klasser var avslutningskoden lik i alle, og diagnostikken var identisk i 40.

Med ravac `ff47097` kjørte jtreg 3 756 tester fra OpenJDK 21 GA. 2 594 bestod, 896 fikk `Failed` og 266 fikk `Error`. Alle 2 587 som bestod med `2fa8538`, bestod igjen. Av de sju nye kontrollerer tre generert bytekode eller klassefilattributter og fire forventet diagnostikk. Av 3 732 tester med registrert ravac-kall bestod 2 579. I 530 tester avvek utskriften fra referansefilen. Av de ni `@ignore`-testene som ble kjørt separat, bestod én, sju fikk `Failed` og én fikk `Error`.

Med `ff47097` fjerner ravac døde grener etter type- og flytkontroll. `ConstFoldTest` får rettlinjet bytekode. `DeadCode` og `TypeCasts` får forventede typeannotasjoner også etter at instruksjoner er fjernet. I en sammenligning av 18 metoder med lokale variabler ga ravac og javac samme antall annotasjoner og bytekodeintervaller for hver metode.

I et generert program med 240 metoder gikk antall betingede hopp fra 5 043 til 1 938 og klassefilen fra 281 374 til 167 515 byte med `-g`. Alle 480 kall ga samme resultat og antall sideeffekter som med javac 21 under JVM-verifisering. En utilgjengelig gren med 9 000 inkrementer kompilerer nå til en kjørbar klassefil på 380 byte. En typefeil i grenen avviser fortsatt programmet.

I 77 sammenligninger av flytkontroll ga ravac og javac samme avslutningskode. 70 ga også identisk diagnostikk. De sju avvikene gjaldt kall til en ukjent metode. I `ff47097` feilet `lvti/ConstantTypes` fordi sammenkjeding av to lokale `final var`-strenger ga en annen objektreferanse enn strengliteralen.

Med `2fa8538` bestod 2 587 tester, 903 fikk `Failed` og 266 fikk `Error`. Alle 2 582 som bestod med `5dad31e`, bestod igjen.

De fem nye er `AddReferenceThis`, `NestTypeAnnotation`, `Synthetic/EnumTest`, `BigEnum` og `AnnotationToStringTest`. En separat javac-klient kan nå bruke `static final int CASE = (int) 3.5` som en `case`-etikett. I 2 422 sammenligninger av feltkonstanter stemte både type og verdi med javac 21. OpenJDKs enum med 4 000 konstanter kompilerer og kjører med JVM-verifisering.

Med `5dad31e` bestod 2 582 tester, 908 fikk `Failed` og 266 fikk `Error`. Alle 2 572 som bestod med `0378903`, bestod igjen.

Ravac sjekker statiske deklarasjoner i indre klasser for Java 8–15. Konstante felt er tillatt. I 216 sammenligninger av deklarasjoner og ytterligere 27 med nestede typer og kombinerte feil ga ravac samme avslutningskode og diagnostikk som javac 21. `InnerNamedConstant_2` får de fire forventede feilene med Java 15 og én med Java 21. `ExpressionSwitch` får riktig diagnostikk med Java 9, men stopper i Java 21-delen ved tilgang til en lokal variabel fra en lokal klasse og ved typeinferens.

Med `0378903` bestod 2 572 tester, 918 fikk `Failed` og 266 fikk `Error`. Alle 2 553 som bestod med `8cab4e8`, bestod igjen.

Ravac kan bygge mot Java 8–15. For mål før Java 11 genererer den tilgangsmetoder for private medlemmer i nestede klasser. Et program med slike tilganger og en lambda i et grensesnitt ga samme utskrift som javac på Java 8u492 med JVM-verifisering. I 24 sammenligninger av språkregler og API-tilgang ga begge kompilatorene samme avslutningskode. Diagnostikken var identisk i 22. Ravac manglet et varsel for `var` på Java 9 og brukte en annen feilmelding for `List.of` på Java 8.

Med `8cab4e8` bestod 2 553 tester, 893 fikk `Failed` og 310 fikk `Error`. Alle 2 550 som bestod med `39b7736`, bestod igjen.

Med `8cab4e8` sjekker ravac tilgang til elementtypen når et varargs-kall oppretter en tabell. `T6313164` får alle fem forventede feil, inkludert to kall der `null` gjør at typeparameteren får sin deklarerte øvre grense. `T7175433` og `Neg18` består også. `VarargsInferredPrivateType` får forventet diagnostikk med Java 21 og stopper i neste del ved `--release 8`. En JVM-test verifiserer også videresending av en ferdig tabell og pakking av elementer med en offentlig undertype.

I 72 sammenligninger med javac 21 ga ravac samme diagnostikk og avslutningskode. De 36 programmene ble kompilert både mot bibliotekets kildekode og mot klassefiler bygget med javac.

Med `39b7736` bestod 2 550 tester, 897 fikk `Failed` og 309 fikk `Error`. Alle 2 542 som bestod med `a60537c`, bestod igjen.

Med `39b7736` varsler ravac om en tabell eller `null` som siste argument i et varargs-kall når argumentet også kan tolkes som ett element. `VarargsWarn` skiller et slikt kall til `invokeWithArguments` fra kall til de signaturpolymorfe metodene. `ErroneousParameters` får alle fem forventede feil med kildeposisjon. I 150 direkte sammenligninger av kall, parameterdeklarasjoner og varselflagg ga ravac og javac 21 samme diagnostikk og avslutningskode.

Med `a60537c` bestod 2 542 tester, 902 fikk `Failed` og 312 fikk `Error`. Alle 2 532 som bestod med `e7914e2`, bestod igjen.

Med `a60537c` gir ravac og javac 21 samme diagnostikk i 43 sammenligninger av overflødige casts. Dette dekker blant annet annoterte typer, jokertegn, nestede casts og konstante felt. I 22 eksempler med `MethodHandle` og `VarHandle` fikk kallene identiske JVM-metodesignaturer. Et program med primitiv returverdi, referanseretur, `void` og betingede argumenter ga samme utskrift med JVM-verifisering.

`TestCP` kontrollerer signaturene i de genererte klassefilene. `MultiReleaseJarAwareSJFM` bruker et metodehåndtak ved kjøring. `a60537c` manglet varselet i `meth/VarargsWarn` for et vanlig kall til `invokeWithArguments` med `Integer[]`.

Med `e7914e2` bestod 2 532 tester, 904 fikk `Failed` og 320 fikk `Error`.

Alle de 2 511 som bestod med `e09d298`, bestod igjen. 21 nye tester består, blant dem `ExtendsScope`, `LambdaConv18` og `MaxDiagsRecompile`. Ravac rapporterer manglende typer med kildeposisjon og avgrenser utskriften med `-Xmaxerrs`. Av 102 direkte sammenligninger av ugyldige programmer ga 93 identisk diagnostikk med javac 21. Blant avvikene var ukjent returtype for et annotasjonselement og feilrekkefølge når et felt har både ukjent type og ukjent annotasjon.

I en separat kjøring av de ni ignorerte testene bestod `AbsolutePathTest` med begge kompilatorene. Ravac fikk sju `Failed` og én `Error`. JDK 21s javac fikk åtte `Failed`.

Med `e09d298` bestod 2 511 tester, 924 fikk `Failed` og 321 fikk `Error`.

Alle de 2 501 som bestod med `3ba7468`, bestod igjen. Tre tidligere avviste programmer kompilerer og kjører, blant dem `UncommonParamNames`. Sju negative tester får forventet diagnostikk for ulovlige tegn, tegnliteraler og tekstblokker.

JVM-refleksjon ga identiske navn for 2 735 Unicode-felt kompilert med ravac og javac 21. En klient kunne også bruke et bibliotek bygget av den andre kompilatoren i begge retninger. For 87 tegnliteraler, strenger og tekstblokker ga 85 samme utfall og 79 identisk diagnostikk eller suksess. Ravac avviser fortsatt uparrede UTF-16-surrogater i strenger og tekstblokker. Ved linjeskift i en uavsluttet streng kan javac rapportere en ekstra syntaksfeil.

Med `3ba7468` bestod 2 501 tester, 934 fikk `Failed` og 321 fikk `Error`.

Fire tester som stoppet på `-encoding`, består nå. `TextBlockLang` og `T6306137` kompilerer og kjører. `TestFilerConstraints` fullfører annotasjonsbehandlingen med ISO-8859-1. `Unmappable` får forventet diagnostikk for en ugyldig ASCII-byte. Alle de 2 497 som bestod med `cdaac02`, bestod igjen.

Ravac og javac 21 ga samme utfall og diagnostikk i 149 sammenligninger av kildekoding. 17 kombinasjoner av tegnsett, aliaser og byteordning ga samme utskrift på JVM-en. Begge kompilerte en Windows-1252-kilde fra en annotasjonsprosessor. Ved både ugyldige byte og syntaksfeil i samme fil kan javac gi flere feilmeldinger enn ravac.

Med `cdaac02` bestod 2 497 tester, 934 fikk `Failed` og 325 fikk `Error`.

Alle de 2 487 som bestod med `ea16871`, bestod igjen. Seks ugyldige programmer får nå forventet avslag, og fire tester får riktig diagnostikk. Endringen dekker blant annet parenteser rundt en hel setning som `(f());`, tilordninger i betingede uttrykk og lambdauttrykk med returtype `void`. Et metodekall med parenteser rundt mottakeren, som `(obj).f();`, er fortsatt gyldig.

Ravac og javac 21 ga samme utfall og diagnostikk for 140 uttrykk i ulike setningsposisjoner og 96 kombinasjoner av tilordninger og betingede uttrykk. Ni programmer med overlastede metoder og lambdauttrykk ga samme resultat på JVM-en.

Med `ea16871` bestod 2 487 tester, 944 fikk `Failed` og 325 fikk `Error`.

Alle de 2 468 som bestod med `cb66a1a`, bestod igjen. 17 tester som stoppet på `-Xlint:serial`, består nå. Det gjelder blant annet alle 13 i `warnings/Serial`. `T6500343b` kompilerer og kjører på JVM-en med betingede konstantuttrykk som `case`-verdier. `CastInCaseLabel` godtar typekonvertering til `String` i en `case`.

Ravac ga samme diagnostikk som javac 21 for 228 varianter av serialiseringsdeklarasjoner. For ytterligere 160 statiske felt viste `javap` samme konstantverdi eller fravær av konstantverdi. En egen JVM-test verifiserte at en klient kompilert med javac kunne bruke ravacs konstant etter at bibliotekklassen ble fjernet. Et gjenstående avvik er at en `double serialVersionUID` initialisert med `1.5 * 3.0` får en ekstra advarsel om manglende konstantverdi.

Med `cb66a1a` bestod 2 468 tester, 946 fikk `Failed` og 342 fikk `Error`.

Alle de 2 451 som bestod med `0e53fbe`, bestod igjen. Seks ugyldige programmer som tidligere kompilerte, får nå forventet avslag. Ti tester får riktig diagnostikk, og ett gyldig program med `finally` kompilerer. Testene dekker blant annet flere unntakstyper i samme `catch`, implisitt ressurslukking og kontrollerte unntak i lambdauttrykk.

En separat sammenligning med javac 21 ga samme diagnostikk for 123 kombinasjoner av `throw`, `catch`, `finally` og `throws`. For ytterligere 25 tilfeller var utfallet likt i alle, med ekstra feilmeldinger i to. Ravac rapporterte en følgefeil i en ugyldig `catch`-blokk og én ekstra unntakstype ved `throw e` etter en flertype-catch.

Med `0e53fbe` bestod 2 451 tester, 963 fikk `Failed` og 342 fikk `Error`.

Alle de 2 424 som bestod med `40eb137`, bestod igjen. Av de 27 nye hadde 16 tidligere kompilert uten forventet avslag, ti hadde avvik i diagnostikken og én hadde fått et feilaktig avslag. Endringene dekker blant annet tilgang ved overstyring, `static`, `final`, kontrollerte unntak og advarsler for generiske returtyper og unntak.

En separat sammenligning mot javac 21 ga samme diagnostikk i 128 kombinasjoner av tilgang og modifikatorer og 192 kombinasjoner av `throws` ved direkte og arvet implementasjon. En JVM-test bekrefter at en anonym klasse kan deklarere og kaste unntak med typeparameter fra den omsluttende metoden.

Med `40eb137` bestod 2 424 tester, 990 fikk `Failed` og 342 fikk `Error`.

Alle de 2 395 som bestod med `95ac721`, bestod igjen. Ravac avviser nå 18 ugyldige programmer som tidligere ble godtatt, og gir forventet diagnostikk i elleve andre tester. Blant dem er `InconsistentReturn` med både `int f()` og `void f()`, og `T7034495` med to grensesnitt som har hvert sitt jokertegn i en typegrense.

En separat sammenligning med javac 21 ga samme konfliktdiagnostikk for 841 returtypepar ved direkte overstyring og de samme 841 parene ved arv fra to grensesnitt. Begge kompilatorene bygde alle de gyldige kombinasjonene, henholdsvis 195 og 169. JVM-en kjørte også en regresjonstest som kaller kovariante og generiske metoder gjennom grensesnittreferanser.

Med `95ac721` bestod 2 395 tester, 1 019 fikk `Failed` og 342 fikk `Error`.

Alle de 2 366 som bestod med `920c4c4`, bestod igjen. Av de 29 nye var 19 ugyldige programmer som ravac tidligere godtok. De øvrige ti får nå forventet diagnostikk. Alle åtte `T6985719`-testene består. I en separat sammenligning med javac 21 ga 529 signaturpar samme utfall og feilmeldinger ved overstyring og ved arv fra to grensesnitt. Ravac godtar fortsatt grensesnittet i `OverrideChecks/InconsistentReturn`, som arver både `int f()` og `void f()`.

Med `920c4c4` bestod 2 366 tester, 1 048 fikk `Failed` og 342 fikk `Error`.

Alle de 2 357 som bestod med `9b04b39`, bestod igjen. `HexFloatLiterals`, `HexThree` og `UnderscoreLiterals` kjørte på JVM-en. Seks negative tester fikk forventet diagnostikk. En separat sammenligning mot javac 21 ga identiske bitmønstre for 3 072 genererte flyttallsliteraler. For det ugyldige uttrykket `0x.p2` i en feltinitialisering skriver ravac fortsatt én ekstra feilmelding om manglende semikolon.

Med `9b04b39` bestod 2 357 tester, 1 057 fikk `Failed` og 342 fikk `Error`.

Alle de 2 320 som bestod med `6c331fe`, bestod igjen. Av de 37 nye fikk 31 forventet avslag og seks kjørte på JVM-en. I gruppen `lambda/MostSpecific` bestod 25 av 32, opp fra én. De sju gjenværende omfatter generisk typeinferens og flagget `--should-stop=ifError=ATTR`.

Med `6c331fe` bestod 2 320 tester, 1 094 fikk `Failed` og 342 fikk `Error`.

Alle de 2 171 som bestod med `756da40`, bestod igjen. Av de 149 nye hadde 55 et prosessorkall med Java-kilder og full kompilering. I 93 brukte prosessorkallene `-proc:only` eller klassenavn som inndata. Én test brukte `-proc:none`. Ytterligere sju tester kom forbi kommandolinjefeilen og feilet senere.

Med `756da40` bestod 2 171 tester, 1 087 fikk `Failed` og 498 fikk `Error`.

Seks flere tester bestod enn med `fe4ddbb`. Fem negative tester fikk forventet diagnostikk, blant annet `BadConstructorModifiers` og `AnnotationTypeElementModifiers` med `--release 16`. Ravac bygde også `T6397044` med en native-metode. Testen bruker deretter JDK-ens kompilator-API for å lese modifikatorer fra sin egen kildefil. Alle tidligere beståtte tester bestod igjen.

Med `fe4ddbb` bestod 2 165 tester, 1 091 fikk `Failed` og 500 fikk `Error`.

Alle de 2 125 som bestod med `8c54f26`, bestod igjen. 40 flere negative tester bestod. Ravac avviste sju programmer som tidligere ble godtatt, og ga forventet diagnostikk i de øvrige 33. I `annotations/repeatingAnnotations` bestod 47 av 49. De to gjenværende krever `--release 8` og `-processor`.

En separat sammenligning med javac 21 dekket 512 kombinasjoner av annotasjon og container. Begge ga samme diagnostikk for de 359 ugyldige kombinasjonene. Begge bygde alle 153 gyldige, og JVM-en verifiserte de 460 klassefilene fra hvert bygg.

Med `8c54f26` bestod 2 125 tester, 1 131 fikk `Failed` og 500 fikk `Error`.

Alle de 2 078 som bestod med `0c32370`, bestod igjen. 47 flere negative tester bestod. Ravac avviste `hashCode()` som annotasjonselement. De øvrige 46 fikk forventet diagnostikk, blant annet alle 15 meldingene i `T6881115` om manglende og dupliserte verdier i nøstede annotasjoner.

Med `0c32370` bestod 2 078 tester, 1 178 fikk `Failed` og 500 fikk `Error`. Alle de 2 055 som bestod med `3ecc932`, bestod igjen.

De 23 nye som bestod, omfatter typeannotasjoner på cast, mottakere, ressurser og alternativer i `catch`. `TestNewCastArray` kjørte klassefilsjekken. `classfile/TypeCasts` fant fortsatt en ekstra annotasjon fordi ravac genererer bytekode for en gren med `if (false)`. To tester gikk fra `Failed` til `Error` da de kom videre til flaggene `-processor` og `-XDaccessInternalAPI`.

Med `3ecc932` bestod 2 055 tester, 1 203 fikk `Failed` og 498 fikk `Error`. Alle de 2 033 som bestod med `bb4a110`, bestod igjen.

Av de 22 nye som bestod, dekker 14 tildeling av variabler ved boolske uttrykk, løkker og `assert`. Åtte bruker javacs historiske flagg `-O`. En separat sammenligning av 490 metoder med boolske uttrykk ga samme diagnostikk som javac 21.

`DeepStringConcat` har 32 001 strengliteraler. Kompileringstiden gikk fra 36,6 ms med `bb4a110` til 16,9 ms med `3ecc932` da parseren begynte å slå dem sammen fortløpende. Median av elleve rene bygg etter én oppvarming, med vekslende kjørerekkefølge og JDK 21. Programmets egen lengdesjekk bestod med `java -Xverify:all`.

Med `bb4a110` bestod 12 flere tester enn med `e49a9d4`. Ti av de 13 testene med `-Xlint:rawtypes` består. Tre feiler fortsatt ved behandling av funksjonelle grensesnitt eller nøstede klasser. To andre lambdatester, `T8023558a` og `T8023558c`, består nå også.

Med `e49a9d4` bestod 19 flere tester enn med `981565d`, fem gyldige programmer og 14 negative tester. JVM-en kjørte `Test255` med alle 255 dimensjoner i én `multianewarray`-instruksjon. Testene `ArrayDims1` til `ArrayDims5` fikk forventet resultat. Ravac støtter også dimensjoner etter metodens parameterliste og avviser statiske medlemsklasser valgt gjennom en parameterisert type. `lambda/MethodReference64` har fortsatt avvik i diagnostikken for konstruktørreferanser.

Med `981565d` bestod 27 flere tester enn med `d54ecb5`. Tre var gyldige programmer som ravac tidligere avviste. De øvrige 24 fikk forventet diagnostikk for uinitialiserte variabler og ulovlige tildelinger. En egen JVM-test verifiserer tildeling av to `final`-felt når en konstruktør returnerer gjennom nøstede `finally`-blokker. I denne revisjonen avviste ravac løkkene i `T4720379` og `T4720751` og godtok lesing av et uinitialisert felt i en anonym klasse i `T4725725`.

Med `d54ecb5` bestod 39 flere tester enn med `a112628`, deriblant alle 19 i `lambdaShapes`. Ravac kompilerer metodene med `strictfp`, typekonverteringen fra `char` til `Character` og `switch` med `static final byte` som etikett. TestNG kjørte 34 tilfeller i `DefaultMethodsTest` og 2 586 i `FDTest`. De øvrige 17 oppføringene i gruppen hadde ingen aktive TestNG-tilfeller. Testkode som bruker `ToolProvider.getSystemJavaCompiler()` kompilerer eksemplene med JDK-ens javac.

Med `a112628` bestod 61 flere tester enn med `fb3207b`, deriblant 28 klassefiltester og 14 enumtester. Ravac kompilerer enumkonstanter med egen klassekropp og konverterer heltall til annotasjonselementets type. Alle seks `TestEnum`-testene i `enum/forwardRef` fikk forventet diagnostikk. Ravac godtar fortsatt enkelte statiske feltreferanser som javac avviser, blant annet i en lambda i en enum-initialisering og ved lesing av en `static final int` initialisert med et metodekall.

Med `fb3207b` bestod 36 av de 38 testene som tidligere stoppet i `ComboTestHelper`. Nå består også `TestInvokeDynamic`. `DiamondAndInnerClassTest` stopper ved `-Xlint:all`. Ravac kompilerer hjelpeklassen og testprogrammene. Testene bruker JDK-ens kompilator-API når de selv kompilerer genererte eksempler.

I `075e386` bestod 66 flere tester enn i `62efb22` etter rettinger i feltoppslag, metodekall, metodereferanser og konstruktørkall med `super`. Av disse var 36 dokumentasjonstester som bruker hjelpeklassen `DocCommentTester`.

### Kompileringstid med `62efb22`

Alle de 1 763 testene som bestod med `62e63cf`, bestod igjen. De tre som tidligere traff tidsgrensen, bestod også. Tabellen viser kompileringstid i en ny prosess med tom utmappe, én oppvarming og median av sju kjøringer per test med JDK 21. For de to lambdatestene bekreftet `javap` at alle 31 kall valgte samme overlast som javac.

| OpenJDK-test | ravac | javac |
| --- | ---: | ---: |
| `DeeplyChainedNonPolyExpressionTest` | 15 ms | 218 ms |
| `NestedLambdaNoGenerics` | 15 ms | 224 ms |
| `NestedLambdaGenerics` | 400 ms | 487 ms |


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

## Delvis bygg med ravac

Bygg med `cargo build --release` og kjør `python3 bench/verify_commons.py ../efm-asic` med JDK 21. Skriptet bygger referansen i en midlertidig klon, kompilerer utvalgte originale produksjonsfiler med ravac, erstatter de tilsvarende klassefilene og kjører hele testsuiten med JVM-verifisering. Alle JAXB-kildene bygges samlet med kun modulens eksterne avhengigheter på classpath. Listen `SOURCES` angir de håndskrevne klassene som bygges med ravac. Skriptet fjerner referanseklassene for disse filene før kompilering.

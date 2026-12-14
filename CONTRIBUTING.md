# Contributing to ravac

Bug reports, feature requests and questions are welcome as [GitHub issues](https://github.com/fiken/ravac/issues).

We do not accept pull requests at this time, and close them without review. If you have a fix, describe it in an issue. A small diff in the issue text is fine.

## Reporting a bug

The most useful reports show a case where ravac and javac disagree. Include:

- the ravac version (`ravac -version`), JDK version and operating system
- the full command line
- a minimal Java program that shows the problem, ideally a single file
- what javac does, and what ravac does instead

For a crash, include the full output. For a problem with a class file, include the output of `javap -c -v` for both compilers.

If you cannot share the code, describe it as closely as you can.

## Requesting a feature

Describe the javac option or language feature you need and how you build (Maven, Gradle or a script). We prioritize javac behavior that ravac lacks.

## Security issues

Do not report security issues in public issues. Use [GitHub's private vulnerability reporting](https://github.com/fiken/ravac/security/advisories/new).

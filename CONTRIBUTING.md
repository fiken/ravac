# Contributing to ravac

Thank you for your interest in ravac.

## Issues, not pull requests

We welcome bug reports, feature requests and questions as [GitHub issues](https://github.com/fiken/ravac/issues).

We do not accept pull requests at this time, and we will close them without review. If you have a fix, describe it in an issue. A short explanation or a small diff in the issue text is welcome.

## Reporting a bug

The most useful bug reports are cases where ravac and javac disagree. Include:

- the ravac version (`ravac -version`), the JDK version and your operating system
- the full command line
- a minimal Java program that shows the problem, ideally a single file
- what javac does with the same input, and what ravac does instead (wrong error, missing error, crash, or a class file that fails verification or behaves differently at runtime)

For a crash, include the full output. For a class file problem, the output of `javap -c -v` for both compilers helps.

If the problem only shows up in a large project and you cannot share it, say so and describe the code as closely as you can.

## Feature requests

Describe the javac option or language feature you need and how you build with it (Maven, Gradle, a script). Requests for javac behavior ravac lacks are the most likely to be acted on.

## Security issues

Do not report security issues in public issues. Use [GitHub's private vulnerability reporting](https://github.com/fiken/ravac/security/advisories/new) instead.

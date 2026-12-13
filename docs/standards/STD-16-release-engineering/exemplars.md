# Exemplars — STD-16 Release engineering

Worked examples of the rules in [STD-16](STD-16.md), as pointers into code or documents that apply them.

For R8–R10, see [Orbit’s promotion procedure](https://github.com/constellation-works/orbit/blob/agent-main/RELEASING.md). It compares the prospective merge tree with the tagged tree before opening the pull request and checks the second parent after merging.

For R3 and R7, test a pull request, a push to `main` and a retry against an existing public release. Each must leave the release and all existing asset digests unchanged.

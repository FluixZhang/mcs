# Static language-runtime contract fixture

`contracts.zip` contains **data for non-executing Rust tests**, not a runnable server or a complete loader. It contains six class files and two module descriptors extracted read-only from these selected upstream runtime artifacts:

- NeoForged FancyModLoader `loader:3.0.45`: `FMLJavaModLanguageProvider`, `LowCodeModLanguageProvider`, `BuiltInLanguageLoader`, `JarVersionLookupHandler`.
- cpw SecureJarHandler `3.0.8`: `JarMetadata`, `SimpleJarMetadata`, and its `module-info.class` (stored as `securejar/module-info.class`).
- OW2 ASM `9.8`: the selected `module-info.class` (stored as `asm/module-info.class`).

The upstream class files retain their respective upstream ownership/licensing. Relevant projects are NeoForged/FancyModLoader, McModLauncher/securejarhandler, and OW2 ASM. This local test-data archive has not been cleared for source redistribution: **before publishing/pushing source containing it, include the applicable upstream license texts, required notices and source/provenance information, and satisfy each upstream license's redistribution obligations.** Saying that licensing is retained is not an exemption. The fixture is referenced only under `cfg(test)` and is not embedded in release binaries; that does not remove obligations when distributing the source/test fixture itself.

The six audited SHA-256 class fingerprints are in `language_runtime.rs`. Their code was inspected with `javap -c -p` without loading/executing a provider. The version contract is:

1. `FMLJavaModLanguageProvider` / `LowCodeModLanguageProvider` inherit `BuiltInLanguageLoader.version()`.
2. For a regular JAR, `JarVersionLookupHandler` supplies `ModuleDescriptor.rawVersion()`; the development-directory fallback is not applicable.
3. For a JAR **without** module-info, SecureJarHandler derives its automatic module version from the Maven coordinate/path. `Implementation-Version` is not the language version.

Tests construct private minimal JARs around these bytes, with explicit manifest/service declarations. They also test ordinary module descriptors, changed bytecode, unknown versions, symlinks/FIFO, duplicate/custom providers, migration, and real prepare/commit flows. Nothing in this fixture is executed. No production launch config, credential, modpack metadata, world, or complete runtime JAR is included.

A different provider/version-lookup/module-construction implementation must remain unknown until independently audited; do not update fingerprints merely to make a warning disappear.

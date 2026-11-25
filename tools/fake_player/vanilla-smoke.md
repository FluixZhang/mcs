# Vanilla smoke matrix

One disposable vanilla server and world per release; JDK 21 for the 1.x rows and JDK 25 for the 26.x rows. PASS means the Rust probe reached the private readiness barrier, the server logged its public chat token, `/kill` incremented `deathCount` to 1, health returned to 20 after respawn, and the player disconnected cleanly. This is a game-protocol test, not certification of every loader build. See the [test instructions](../validation-player/README.md) to reproduce.

## Protocol 763 addition

A fresh release build (`ad2fe422700f7a865eca390dc9513fc7c2e59523bd038c8c6e2397120f12dbea`) passed the same real offline-player checks on these official vanilla bundles, including normal public chat and server-observed leave:

| Minecraft | Wire | Server JAR SHA-256 |
| --- | --- | --- |
| 1.20.1 | 763 | `3af73a9dc5a102e38147946360dd27d4d70bae7055bf91cf2151cd5d121b79e0` |
| 1.20.6 | 766 | `c6d01d018ca782e506f0ec60652d47fd565078be9122b625c1681bc86c29c7ec` |

Protocol 763 has no configuration state. The helper sends its Play settings only after Join Game, not immediately on Login Success; sending a Play packet too early raced the 1.20.1 server's login decoder. The independent socket fixture covers that boundary.

## Earlier release evidence

```text
as-tested release probe SHA-256: 8598079a35ded7841c6cfe5da6e8061f1a126c284ee16e7f2bf4136006f2bc26
release	protocol	server JAR SHA-256	candidate
1.20.2	764	1daee4838569ad46e41f0a6f459684c500c7f2685356a40cfb7e838d6e78eae8	PASS
1.20.3	765	36ed89be93f182034df0678bce957b5442f0c6905f41e94ff6a0521b2e138bae	PASS
1.20.4	765	c03fa6f39daa69ddf413c965a3a83084db746a7a138ce535a693293b5472d363	PASS
1.20.5	766	f8f6a38fededc12d6bbac21e5341c168a7c9bf4ef90193fcf0abcc1366c42bac	PASS
1.20.6	766	c6d01d018ca782e506f0ec60652d47fd565078be9122b625c1681bc86c29c7ec	PASS
1.21	767	c96394da86f9d9f9ef7ca2d2ee1f2f0980c29b7aa5c94b43c02c50435dbcf53f	PASS
1.21.1	767	e3bc55693e93cda0188f2e60aea28113fc647c5e85a15fa3d1b347349231b4bb	PASS
1.21.10	773	5bb64dc47379903e8f288bd6a4b276e889075c5c0f4c0b714e958d835c1874e7	PASS
1.21.11	774	f83b8e093865806f931c7e34aae41b177d4c076335263dd124c75d6d65dd1726	PASS
1.21.2	768	3bcbca82b23b0a13f745e25ca5956e33a6f4ccfb5ed451b961c943c0f790418d	PASS
1.21.3	768	e153b89b02c0839cdf5e8c1d57c80dd42a3fffb80c60817632080c041bf8afb5	PASS
1.21.4	769	1066970b09e9c671844572291c4a871cc1ac2b85838bf7004fa0e778e10f1358	PASS
1.21.5	770	ae7681dadce21b6b4017d28e7eb567d86b6c100a6969994f540b9e54f812dc29	PASS
1.21.6	771	08abf384c48afb9e822144ad8a99166482857994389269e26c6a04c6c91d9171	PASS
1.21.7	772	b955b8f75d811cc326179472174941358eeaf97a68999ee119ccd3873350c4ee	PASS
1.21.8	772	2349d9a8f0d4be2c40e7692890ef46a4b07015e7955b075460d02793be7fbbe7	PASS
1.21.9	773	ebc5161abcd57523c14a04ce108f0b671da0d0d74a28926b19a7d139ebabaf31	PASS
26.1	775	98ab064389a8b34d48ac3d4c5ed858dd9433d0dfd1a12e1cbbda916448d92994	PASS
26.1.1	775	d792784979722dc35144acffb953554e707445c62450550044c4281e632cbbcc	PASS
26.1.2	775	cd47e7c38328f64768fd17af8fcd8b22496b40b63d4ffee81e71ae059fedcb42	PASS
26.2	776	cdacdfb25898de5e4b4b0e5ddcc2722f77067e46605709c2d886c000ebb63ec5	PASS
26.3	777	d052f14d7a173734fba553711e5b570162e2f2a313267ee31a21b975a679be64	PASS
```

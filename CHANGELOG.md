# Changelog

## [0.11.9](https://github.com/home-operations/kopiur/compare/0.11.8...0.11.9) (2027-01-02)


### Miscellaneous Chores

* **rust:** update crate thiserror (2.0.31 → 2.0.32) ([#945](https://github.com/home-operations/kopiur/issues/945)) ([d83864c](https://github.com/home-operations/kopiur/commit/d83864c7a6730174343b6ceb00312b86c5be830f))

## [0.11.8](https://github.com/home-operations/kopiur/compare/0.11.7...0.11.8) (2027-01-02)


### Features

* back up to an existing kopia repository server ([#939](https://github.com/home-operations/kopiur/issues/939)) ([d8c5b0e](https://github.com/home-operations/kopiur/commit/d8c5b0e689fb944b1a3fd9e070e83e3f4894aadd))
* **ui:** redesign the console, keep it live and consistent, and stop doctor flagging waiting restores ([#915](https://github.com/home-operations/kopiur/issues/915)) ([#931](https://github.com/home-operations/kopiur/issues/931)) ([27cfce0](https://github.com/home-operations/kopiur/commit/27cfce06e055dad78eb297d244b1bc94859c9650))


### Bug Fixes

* keep replicated copies safe from kopia retention, log migrate errors, clean up after failed backups ([#938](https://github.com/home-operations/kopiur/issues/938)) ([da47c02](https://github.com/home-operations/kopiur/commit/da47c0229024dd923eb5dd35a1e0f9c15cdef1ba))


### Miscellaneous Chores

* **github-action:** update action jdx/mise-action (v5.7.0 → v5.7.1) ([#928](https://github.com/home-operations/kopiur/issues/928)) ([8153db3](https://github.com/home-operations/kopiur/commit/8153db32b903938555528305d5b373626624e24e))
* **github-action:** update action jdx/packslip (v1.12.2 → v1.13.0) ([#927](https://github.com/home-operations/kopiur/issues/927)) ([f089190](https://github.com/home-operations/kopiur/commit/f0891901b2df9185daa04e350f4914bdc040fb77))
* **mise:** update tool github:oxc-project/oxc (0.84.0 → 0.85.0) ([#936](https://github.com/home-operations/kopiur/issues/936)) ([c341256](https://github.com/home-operations/kopiur/commit/c3412562c349b8a9400b84331e69e363bdf15ea4))
* **mise:** update tool pnpm (12.30.1 → 12.31.0) ([#924](https://github.com/home-operations/kopiur/issues/924)) ([43b193a](https://github.com/home-operations/kopiur/commit/43b193a6d7d499643824587b298bc5d1f833913e))
* **mise:** update tool zizmor (1.33.1 → 1.34.0) ([#943](https://github.com/home-operations/kopiur/issues/943)) ([c28fd08](https://github.com/home-operations/kopiur/commit/c28fd089c52025f7c897ea981d4013ede8c033ae))
* **rust:** update crate anyhow (1.0.105 → 1.0.106) ([#942](https://github.com/home-operations/kopiur/issues/942)) ([5fe0404](https://github.com/home-operations/kopiur/commit/5fe040495d1acec153bf86c357195905f38fe39a))
* **rust:** update crate reqwest (0.13.5 → 0.13.6) ([#929](https://github.com/home-operations/kopiur/issues/929)) ([4efb015](https://github.com/home-operations/kopiur/commit/4efb01527420ecffc296932b3d38a2b1d6acad40))
* **rust:** update crate serde_json (1.0.157 → 1.0.158) ([#930](https://github.com/home-operations/kopiur/issues/930)) ([3744eb8](https://github.com/home-operations/kopiur/commit/3744eb82bd7ce27da1baf12f226544c0a27a0c9d))
* **rust:** update crate thiserror (2.0.24 → 2.0.25) ([#923](https://github.com/home-operations/kopiur/issues/923)) ([4b74aec](https://github.com/home-operations/kopiur/commit/4b74aec99ca5767de6714402311c4e96a8873206))
* **rust:** update crate thiserror (2.0.25 → 2.0.26) ([#925](https://github.com/home-operations/kopiur/issues/925)) ([a67662b](https://github.com/home-operations/kopiur/commit/a67662b947924e8b50a514981df036b394b693c4))
* **rust:** update crate thiserror (2.0.26 → 2.0.27) ([#926](https://github.com/home-operations/kopiur/issues/926)) ([838c756](https://github.com/home-operations/kopiur/commit/838c75665bcd6192ab0c33df99fc81817fc69c5c))
* **rust:** update crate thiserror (2.0.27 → 2.0.28) ([#932](https://github.com/home-operations/kopiur/issues/932)) ([b2e3365](https://github.com/home-operations/kopiur/commit/b2e3365ee85419200b4616507e959e0f3c244f69))
* **rust:** update crate thiserror (2.0.28 → 2.0.31) ([#940](https://github.com/home-operations/kopiur/issues/940)) ([71f6ed7](https://github.com/home-operations/kopiur/commit/71f6ed7c6ef61699413af6dc8d015aa42fa7e38c))
* **rust:** update crate tokio (1.55.0 → 1.55.1) ([#921](https://github.com/home-operations/kopiur/issues/921)) ([460d29e](https://github.com/home-operations/kopiur/commit/460d29ed06da8e9aed168c5259bfb777f34c7b13))

## [0.11.7](https://github.com/home-operations/kopiur/compare/0.11.6...0.11.7) (2026-12-27)


### Bug Fixes

* browse self-managed creds, bounded names, per-repository verify cap ([#893](https://github.com/home-operations/kopiur/issues/893), [#887](https://github.com/home-operations/kopiur/issues/887), [#892](https://github.com/home-operations/kopiur/issues/892)) ([#910](https://github.com/home-operations/kopiur/issues/910)) ([5e5e5f9](https://github.com/home-operations/kopiur/commit/5e5e5f90b90ee4207f55214789258eea0f9030c6))


### Miscellaneous Chores

* **container:** update image busybox (2d0d916 → 850f8d5) ([#886](https://github.com/home-operations/kopiur/issues/886)) ([fa017c3](https://github.com/home-operations/kopiur/commit/fa017c39e5c4d327d3506b95b47f4ece6b3afca9))
* **container:** update image busybox (a46257e → 2d0d916) ([#883](https://github.com/home-operations/kopiur/issues/883)) ([6a6823a](https://github.com/home-operations/kopiur/commit/6a6823ab534e5fd236f4ca881fe180ba3e5a5209))
* **deps:** update vendir https://github.com/kubernetes-csi/external-resizer (v2.3.0 → v2.3.1) ([#779](https://github.com/home-operations/kopiur/issues/779)) ([a8b3def](https://github.com/home-operations/kopiur/commit/a8b3def6365c6ef142d55d5c88af825ca7e70683))
* **deps:** update vendir https://github.com/kubernetes-sigs/gateway-api (v1.7.0 → v1.7.1) ([#896](https://github.com/home-operations/kopiur/issues/896)) ([093fcba](https://github.com/home-operations/kopiur/commit/093fcba9cd1be61a1236a93dd4cb6965d070c4a5))
* **github-action:** update action codecov/codecov-action (v7.1.1 → v7.2.0) ([#918](https://github.com/home-operations/kopiur/issues/918)) ([f9a3286](https://github.com/home-operations/kopiur/commit/f9a3286eea9b635396f3d522f09d529060243d51))
* **github-action:** update action docker/github-builder (v1.21.0 → v1.22.0) ([#899](https://github.com/home-operations/kopiur/issues/899)) ([aafc6dc](https://github.com/home-operations/kopiur/commit/aafc6dc3f67356cd91c732cc9c7014e87829395e))
* **github-action:** update action googleapis/release-please-action (v5.0.1 → v5.0.2) ([#879](https://github.com/home-operations/kopiur/issues/879)) ([a133276](https://github.com/home-operations/kopiur/commit/a13327646ac612bd98fa0eb2c438c1d664a3429e))
* **github-action:** update action googleapis/release-please-action (v5.0.2 → v5.0.3) ([#891](https://github.com/home-operations/kopiur/issues/891)) ([6d11d86](https://github.com/home-operations/kopiur/commit/6d11d86ace51b6ad82ee4629448e123592605929))
* **github-action:** update action jdx/mise-action (v5.6.0 → v5.6.1) ([#889](https://github.com/home-operations/kopiur/issues/889)) ([22c8770](https://github.com/home-operations/kopiur/commit/22c87704e210897a12a6994b4601836de57b14af))
* **github-action:** update action jdx/mise-action (v5.6.1 → v5.6.2) ([#898](https://github.com/home-operations/kopiur/issues/898)) ([9e5eda9](https://github.com/home-operations/kopiur/commit/9e5eda971ce0819c3c3ab61b2bbe8c54821117d9))
* **github-action:** update action jdx/mise-action (v5.6.2 → v5.7.0) ([#919](https://github.com/home-operations/kopiur/issues/919)) ([5efdc6c](https://github.com/home-operations/kopiur/commit/5efdc6c1f429750bbeadd8734276a1a9593aa07b))
* **github-action:** update action jdx/packslip (v1.12.0 → v1.12.1) ([#895](https://github.com/home-operations/kopiur/issues/895)) ([8520ca4](https://github.com/home-operations/kopiur/commit/8520ca4b613049ab053d55d43201d0c9e33d23b3))
* **github-action:** update action jdx/packslip (v1.12.1 → v1.12.2) ([#917](https://github.com/home-operations/kopiur/issues/917)) ([904f727](https://github.com/home-operations/kopiur/commit/904f7278dcdc8eb6a6616d66a767c13f21cb1203))
* **github-action:** update github-actions ([#909](https://github.com/home-operations/kopiur/issues/909)) ([13bd400](https://github.com/home-operations/kopiur/commit/13bd400b80d4e60f1135a35fccdc311319384470))
* **mise:** update mise tools ([#775](https://github.com/home-operations/kopiur/issues/775)) ([dcf661c](https://github.com/home-operations/kopiur/commit/dcf661c097c53f23273471f92be334c47f5f50f5))
* **mise:** update mise tools ([#906](https://github.com/home-operations/kopiur/issues/906)) ([2a03f8f](https://github.com/home-operations/kopiur/commit/2a03f8f6ae849434e41ba4956aa51fc4fc3b13e1))
* **mise:** update tool aqua:dadav/helm-schema (0.24.0 → 0.25.0) ([#897](https://github.com/home-operations/kopiur/issues/897)) ([1c6c49c](https://github.com/home-operations/kopiur/commit/1c6c49c60a13bdac5b3bf1e34a5773baeb21161a))
* **mise:** update tool cosign (3.1.6 → 3.1.7) ([#908](https://github.com/home-operations/kopiur/issues/908)) ([832032e](https://github.com/home-operations/kopiur/commit/832032e39a6954d511083c10b02366a7da9f2f1a))
* **mise:** update tool github:oxc-project/oxc (0.83.0 → 0.84.0) ([#916](https://github.com/home-operations/kopiur/issues/916)) ([3a1146a](https://github.com/home-operations/kopiur/commit/3a1146ac3d1b71553716fbe8f39459f420b61595))
* **mise:** update tool helm-docs (1.15.1 → 1.16.0) ([#900](https://github.com/home-operations/kopiur/issues/900)) ([ba060e8](https://github.com/home-operations/kopiur/commit/ba060e81936563f189d889d1935c8d9274516ed7))
* **mise:** update tool helm-docs (1.16.0 → 1.16.1) ([#905](https://github.com/home-operations/kopiur/issues/905)) ([16669fe](https://github.com/home-operations/kopiur/commit/16669fe0c5684ad83e4efce0a072607415d568ae))
* **mise:** update tool kubectl (1.37.4 → 1.38.0) ([#901](https://github.com/home-operations/kopiur/issues/901)) ([602c045](https://github.com/home-operations/kopiur/commit/602c04546fedfa250497e3a54678d022ed14c207))
* **mise:** update tool lefthook (2.3.2 → 2.3.3) ([#890](https://github.com/home-operations/kopiur/issues/890)) ([b1047d6](https://github.com/home-operations/kopiur/commit/b1047d660671f06dd88b1fd60e1a57033d79ee06))
* **mise:** update tool node (26.15.0 → v26.15.1) ([#903](https://github.com/home-operations/kopiur/issues/903)) ([39df97e](https://github.com/home-operations/kopiur/commit/39df97e1c9ae33a4aa8fcf48f2f7cc06b6469bbf))
* **mise:** update tool pnpm (12.28.0 → 12.29.0) ([#880](https://github.com/home-operations/kopiur/issues/880)) ([8b28c01](https://github.com/home-operations/kopiur/commit/8b28c013ba6dbabd0a00c268bcc229fcda65eee0))
* **mise:** update tool pnpm (12.29.0 → 12.30.0) ([#902](https://github.com/home-operations/kopiur/issues/902)) ([707f038](https://github.com/home-operations/kopiur/commit/707f038d2071d429644bc70d0cac17354cdc1178))
* **mise:** update tool promtool (3.16.0 → 3.17.0) ([#885](https://github.com/home-operations/kopiur/issues/885)) ([444eb0c](https://github.com/home-operations/kopiur/commit/444eb0c7f0aa5a5458bb59202cba3722f7f5a7bf))
* **mise:** update tool yq (4.54.3 → 4.55.1) ([#888](https://github.com/home-operations/kopiur/issues/888)) ([2f3ee75](https://github.com/home-operations/kopiur/commit/2f3ee75438fbb885ae765da394e3ccf5f926c441))
* **npm:** update dependency mermaid to v13 ([#894](https://github.com/home-operations/kopiur/issues/894)) ([d9c66bd](https://github.com/home-operations/kopiur/commit/d9c66bd5f2ad6bf9b155c4bd0ff41485ed570bfa))
* **rust:** update crate anyhow (1.0.104 → 1.0.105) ([#776](https://github.com/home-operations/kopiur/issues/776)) ([6273e01](https://github.com/home-operations/kopiur/commit/6273e017d54980b62f8189ba6d2456066089f402))
* **rust:** update crate libc (0.2.191 → 0.2.192) ([#904](https://github.com/home-operations/kopiur/issues/904)) ([1e41d2b](https://github.com/home-operations/kopiur/commit/1e41d2b115f71393f6a0c20f6053edfc27dc8e4a))
* **rust:** update crate thiserror (2.0.21 → 2.0.22) ([#912](https://github.com/home-operations/kopiur/issues/912)) ([bb275fc](https://github.com/home-operations/kopiur/commit/bb275fcb6ec264b31c2d99db8d3d449bd42c3294))
* **rust:** update crate thiserror (2.0.22 → 2.0.24) ([#914](https://github.com/home-operations/kopiur/issues/914)) ([1d54e57](https://github.com/home-operations/kopiur/commit/1d54e57dbab9f500e6cba5743da38bd06a94b004))
* **rust:** update crate tokio (1.54.2 → 1.55.0) ([#907](https://github.com/home-operations/kopiur/issues/907)) ([841a1df](https://github.com/home-operations/kopiur/commit/841a1df89e69d1bb8b6753e94df39c9757884685))
* **rust:** update tokio-tracing monorepo ([#884](https://github.com/home-operations/kopiur/issues/884)) ([29e910d](https://github.com/home-operations/kopiur/commit/29e910d6d87256373714ce8cf77af33c3298049b))

## [0.11.6](https://github.com/home-operations/kopiur/compare/0.11.5...0.11.6) (2026-12-12)


### Features

* run-outcome readiness and GitOps manual backup trigger ([#871](https://github.com/home-operations/kopiur/issues/871)) ([#876](https://github.com/home-operations/kopiur/issues/876)) ([99306f5](https://github.com/home-operations/kopiur/commit/99306f5fa9a6e04ac08ee99f21403a36b92f6d10))


### Bug Fixes

* run-outcome follow-ups from the [#876](https://github.com/home-operations/kopiur/issues/876) review ([#878](https://github.com/home-operations/kopiur/issues/878)) ([bea34bd](https://github.com/home-operations/kopiur/commit/bea34bd45b3aed369a4a0069533be3c72217ff25))


### Miscellaneous Chores

* **github-action:** update action googleapis/release-please-action (v5.0.0 → v5.0.1) ([#872](https://github.com/home-operations/kopiur/issues/872)) ([a0f798a](https://github.com/home-operations/kopiur/commit/a0f798ae0a057ed93206cf84b3b5a712ce47b63d))
* **github-action:** update github-actions ([#868](https://github.com/home-operations/kopiur/issues/868)) ([71cb189](https://github.com/home-operations/kopiur/commit/71cb189bc75ba1d4a012b6fb9d73abed62e78ec4))
* **mise:** update tool kubectl (1.37.3 → 1.37.4) ([#874](https://github.com/home-operations/kopiur/issues/874)) ([8e8393e](https://github.com/home-operations/kopiur/commit/8e8393edd10cbc53e2685e2321692baf2cd3f37f))
* **npm:** update dependency pnpm (12.28.0 → 12.29.0) ([#869](https://github.com/home-operations/kopiur/issues/869)) ([08b4695](https://github.com/home-operations/kopiur/commit/08b46959ab0f0539bea2867260135f7c801218df))
* **rust:** update crate sha2 (0.11.0 → 0.11.3) ([#877](https://github.com/home-operations/kopiur/issues/877)) ([7a0a60e](https://github.com/home-operations/kopiur/commit/7a0a60e02e5a09cdcbf8ce9ef32fb232f8ea8a6b))
* **rust:** update crate tokio (1.54.1 → 1.54.2) ([#875](https://github.com/home-operations/kopiur/issues/875)) ([51311e2](https://github.com/home-operations/kopiur/commit/51311e21254437e68dfb18d1e491c6db33ee3479))

## [0.11.5](https://github.com/home-operations/kopiur/compare/0.11.4...0.11.5) (2026-12-10)


### Bug Fixes

* **observability:** bind per-object metric series to their object's lifetime ([#862](https://github.com/home-operations/kopiur/issues/862)) ([5590bf6](https://github.com/home-operations/kopiur/commit/5590bf68a4d3a88197120d3ee036930071d37e9b))


### Miscellaneous Chores

* **mise:** update mise tools ([#858](https://github.com/home-operations/kopiur/issues/858)) ([8122b8f](https://github.com/home-operations/kopiur/commit/8122b8f5e21813bf1f18506ff0be9014fd93c513))
* **mise:** update tool aqua:taiki-e/cargo-llvm-cov (0.9.2 → 0.9.3) ([#847](https://github.com/home-operations/kopiur/issues/847)) ([a156ca1](https://github.com/home-operations/kopiur/commit/a156ca11a3b6966c9be5c6bf0df81ce839ca8da1))
* **mise:** update tool lefthook (2.2.4 → 2.3.1) ([#852](https://github.com/home-operations/kopiur/issues/852)) ([9716dc3](https://github.com/home-operations/kopiur/commit/9716dc3a8bc0009a2be5c21bed0b64d0276b84af))
* **mise:** update tool lefthook (2.3.1 → 2.3.2) ([#863](https://github.com/home-operations/kopiur/issues/863)) ([29d4c84](https://github.com/home-operations/kopiur/commit/29d4c844518fa1159446a964e9b006b957d3bbe6))
* **mise:** update tool node (26.14.0 → v26.15.0) ([#860](https://github.com/home-operations/kopiur/issues/860)) ([67db15d](https://github.com/home-operations/kopiur/commit/67db15dae05b453a7cc63df88dd64ef134d47e47))
* **mise:** update tool pnpm (12.26.0 → 12.27.0) ([#855](https://github.com/home-operations/kopiur/issues/855)) ([0ce85ca](https://github.com/home-operations/kopiur/commit/0ce85ca2634c42d647addef42a9f0c6e469668bc))
* **mise:** update tool rust (1.100.0 → 1.100.1) ([#810](https://github.com/home-operations/kopiur/issues/810)) ([19b2e9c](https://github.com/home-operations/kopiur/commit/19b2e9c05b6aaf34ab0413d0e97f26296c209745))
* **npm:** update dependency @tanstack/react-query (5.108.4 → 5.108.5) ([#843](https://github.com/home-operations/kopiur/issues/843)) ([adbfacc](https://github.com/home-operations/kopiur/commit/adbfacce17358acf58942647913f1a0716e3c8ec))
* **npm:** update dependency lucide-react (1.87.0 → 1.88.0) ([#841](https://github.com/home-operations/kopiur/issues/841)) ([88997d4](https://github.com/home-operations/kopiur/commit/88997d4bff8ca157135d31f432d6fcebb8033ec1))
* **npm:** update dependency pnpm (12.26.0 → 12.28.0) ([#856](https://github.com/home-operations/kopiur/issues/856)) ([88faee2](https://github.com/home-operations/kopiur/commit/88faee2ce719f1cc0915f2b0be17054535cfea1c))
* **npm:** update dependency starlight-links-validator (0.27.1 → 0.27.2) ([#864](https://github.com/home-operations/kopiur/issues/864)) ([203ea67](https://github.com/home-operations/kopiur/commit/203ea675af79bed8c91cd27536e18924bf69724c))
* **npm:** update dependency typescript-eslint (8.74.0 → 8.75.0) ([#853](https://github.com/home-operations/kopiur/issues/853)) ([3bf4727](https://github.com/home-operations/kopiur/commit/3bf47279b0581783612484e7c77a9941c5a68851))
* **npm:** update web ui dependencies ([#846](https://github.com/home-operations/kopiur/issues/846)) ([150fae2](https://github.com/home-operations/kopiur/commit/150fae276bad45516c23597d22ed064a217dd147))
* **npm:** update web ui dependencies ([#850](https://github.com/home-operations/kopiur/issues/850)) ([65dd85f](https://github.com/home-operations/kopiur/commit/65dd85f77caf6e27c8cfdd5098d5ab520c3574c2))
* **npm:** update web ui dependencies ([#857](https://github.com/home-operations/kopiur/issues/857)) ([3a11f03](https://github.com/home-operations/kopiur/commit/3a11f033507380cd183426df8857afd20a282b42))
* **rust:** update crate chrono (0.4.45 → 0.4.46) ([#865](https://github.com/home-operations/kopiur/issues/865)) ([c926e9d](https://github.com/home-operations/kopiur/commit/c926e9d0966811335d7996c274da3e6d275c77c8))
* **rust:** update crate rand (0.10.4 → 0.10.5) ([#859](https://github.com/home-operations/kopiur/issues/859)) ([340e244](https://github.com/home-operations/kopiur/commit/340e2445bc8851054eb27c269543be58ab70051a))
* **rust:** update crate rcgen (0.14.11 → 0.14.12) ([#851](https://github.com/home-operations/kopiur/issues/851)) ([671a950](https://github.com/home-operations/kopiur/commit/671a950a35b6b06e3a71e187e7109cad79608690))
* **rust:** update crate serde (1.0.229 → 1.0.230) ([#854](https://github.com/home-operations/kopiur/issues/854)) ([06197ea](https://github.com/home-operations/kopiur/commit/06197ea8c01308943d9c16c2a833ed16ca478a48))
* **rust:** update crate serde_json (1.0.154 → 1.0.155) ([#844](https://github.com/home-operations/kopiur/issues/844)) ([1260c58](https://github.com/home-operations/kopiur/commit/1260c5877c81a6314d0c923bcd34789d103c4d8c))
* **rust:** update crate serde_json (1.0.155 → 1.0.156) ([#845](https://github.com/home-operations/kopiur/issues/845)) ([5193e31](https://github.com/home-operations/kopiur/commit/5193e313b26aaffd55041085df3fe393ba2a16a6))
* **rust:** update crate serde_json (1.0.156 → 1.0.157) ([#848](https://github.com/home-operations/kopiur/issues/848)) ([4b0e8e0](https://github.com/home-operations/kopiur/commit/4b0e8e036b212967a14fc364c3dc1667c965c1d9))

## [0.11.4](https://github.com/home-operations/kopiur/compare/0.11.3...0.11.4) (2026-12-05)


### Features

* **api:** per-recipe mover placement on MoverSpec ([#833](https://github.com/home-operations/kopiur/issues/833)) ([447e0d9](https://github.com/home-operations/kopiur/commit/447e0d9e610e3b0e4288c79c9fe7c6540a0c0a99))


### Bug Fixes

* **docker:** always rebuild workspace crates so a shared cargo cache can't ship another tree's binary ([#839](https://github.com/home-operations/kopiur/issues/839)) ([a30da7d](https://github.com/home-operations/kopiur/commit/a30da7d71b701b1c9ea67fb7e28f24afa914984d))
* **kopia:** classify connect-path connection drops as RepositoryUnavailable ([#831](https://github.com/home-operations/kopiur/issues/831)) ([66e1034](https://github.com/home-operations/kopiur/commit/66e1034164dd5a0889b02aa0042aa9494f68535c))
* **ops:** warn when a maintenance run's target search was namespace-only ([#820](https://github.com/home-operations/kopiur/issues/820)) ([160a962](https://github.com/home-operations/kopiur/commit/160a962fbc98b098a5c66d1143441e956045ab58))
* **snapshot:** pin the afterSnapshot plan at launch so added hooks never fire for finished runs ([#838](https://github.com/home-operations/kopiur/issues/838)) ([7d81f72](https://github.com/home-operations/kopiur/commit/7d81f721b1a9040547c5f34ad7712081ba52c5e1))


### Miscellaneous Chores

* **github-action:** update action jdx/packslip (v1.11.5 → v1.11.6) ([#826](https://github.com/home-operations/kopiur/issues/826)) ([a7e9d66](https://github.com/home-operations/kopiur/commit/a7e9d66506e7e0f1bba88074260bdea1d8fbd436))
* **github-action:** update github-actions ([#836](https://github.com/home-operations/kopiur/issues/836)) ([55ddf5c](https://github.com/home-operations/kopiur/commit/55ddf5cad707ed06b1d5cf49c9e7af6ef94441d0))
* **mise:** update tool helm-docs (1.14.2 → 1.15.0) ([#827](https://github.com/home-operations/kopiur/issues/827)) ([b5da1e4](https://github.com/home-operations/kopiur/commit/b5da1e4ff43dddbea5447cde7de25927b6a27f7c))
* **mise:** update tool helm-docs (1.15.0 → 1.15.1) ([#834](https://github.com/home-operations/kopiur/issues/834)) ([0361389](https://github.com/home-operations/kopiur/commit/0361389bc138ef25b18b5a72f78a5e4cbb7bc7ed))
* **mise:** update tool node (26.13.1 → v26.14.0) ([#824](https://github.com/home-operations/kopiur/issues/824)) ([77d02bd](https://github.com/home-operations/kopiur/commit/77d02bda97d27c1478de1d177856a2d85c2451e4))
* **mise:** update tool pnpm (12.23.0 → 12.25.0) ([#814](https://github.com/home-operations/kopiur/issues/814)) ([dd80309](https://github.com/home-operations/kopiur/commit/dd803094f04dfd4a89a77e8f447188261ef9921c))
* **mise:** update tool pnpm (12.25.0 → 12.25.1) ([#823](https://github.com/home-operations/kopiur/issues/823)) ([8f6bb1e](https://github.com/home-operations/kopiur/commit/8f6bb1ecfb3da0eb951902c5c3c8a760ca3b4688))
* **mise:** update tool pnpm (12.25.1 → 12.26.0) ([#837](https://github.com/home-operations/kopiur/issues/837)) ([ac4803f](https://github.com/home-operations/kopiur/commit/ac4803f6ccf805de1cf4a7cd2bb593696a13ab76))
* **npm:** update dependency lucide-react (1.86.0 → 1.87.0) ([#828](https://github.com/home-operations/kopiur/issues/828)) ([cb1ac3b](https://github.com/home-operations/kopiur/commit/cb1ac3b99ad7d4340fba5d709e3eb06508eb528d))
* **npm:** update web ui dependencies ([#811](https://github.com/home-operations/kopiur/issues/811)) ([395665e](https://github.com/home-operations/kopiur/commit/395665e5a48f1d807af829e82fa908db4b649e82))
* **npm:** update web ui dependencies ([#825](https://github.com/home-operations/kopiur/issues/825)) ([469ef07](https://github.com/home-operations/kopiur/commit/469ef07a59647c0b508105548556cead2cad6bd4))
* **rust:** update crate kube (5.2.0 → 5.3.0) ([#840](https://github.com/home-operations/kopiur/issues/840)) ([9dfc0f5](https://github.com/home-operations/kopiur/commit/9dfc0f54cd15a6f9790b12f37c8d65a66f984f6d))
* **rust:** update crate rcgen (0.14.10 → 0.14.11) ([#835](https://github.com/home-operations/kopiur/issues/835)) ([dd6bc5e](https://github.com/home-operations/kopiur/commit/dd6bc5e694381e4ba1ff233d878846683edf08a4))

## [0.11.3](https://github.com/home-operations/kopiur/compare/0.11.2...0.11.3) (2026-12-02)


### Features

* **release:** publish a signed packslip with each release ([#808](https://github.com/home-operations/kopiur/issues/808)) ([3233596](https://github.com/home-operations/kopiur/commit/3233596b63e630534171cb53b43ef64454c15198))


### Bug Fixes

* staged-PVC detach wait, doctor 'not permitted', Restore credentials reclaim, retry after a repository outage ([#815](https://github.com/home-operations/kopiur/issues/815)) ([299f2d4](https://github.com/home-operations/kopiur/commit/299f2d4733c4059f391f42fdcf8185b238bed832))


### Code Refactoring

* 500-line file cap, tests in their own files, workspace dedup, complexity ratchet ([#818](https://github.com/home-operations/kopiur/issues/818)) ([76c8fc1](https://github.com/home-operations/kopiur/commit/76c8fc1afe70958bf9b6701b22ddb742dfdfece9))


### Continuous Integration

* **release:** compress image layers with zstd ([a91be98](https://github.com/home-operations/kopiur/commit/a91be98238f27f0581c675d525f065368f552c99))


### Miscellaneous Chores

* **deps:** update vendir https://github.com/kubernetes-csi/external-attacher (v4.13.0 → v4.13.1) ([#777](https://github.com/home-operations/kopiur/issues/777)) ([a4269d0](https://github.com/home-operations/kopiur/commit/a4269d00abaf8531def52052004b07947f8ad7ac))
* **deps:** update vendir https://github.com/kubernetes-csi/external-provisioner (v6.4.0 → v6.4.1) ([#778](https://github.com/home-operations/kopiur/issues/778)) ([f55505e](https://github.com/home-operations/kopiur/commit/f55505e3ed9da48bbe25fcdafce65332f4a39ba1))
* **deps:** update vendir https://github.com/kubernetes-csi/external-snapshotter (v8.7.0 → v8.7.1) ([#780](https://github.com/home-operations/kopiur/issues/780)) ([4b5d3e0](https://github.com/home-operations/kopiur/commit/4b5d3e06169da3a78c26100e814a86a670114705))
* **github-action:** update action actions/setup-go (v7.0.0 → v7.1.0) ([#765](https://github.com/home-operations/kopiur/issues/765)) ([a5ad064](https://github.com/home-operations/kopiur/commit/a5ad064d154a279a19709dfa4614086cf2000d8b))
* **github-action:** update action jdx/mise-action (v5.3.0 → v5.4.0) ([#816](https://github.com/home-operations/kopiur/issues/816)) ([92469fd](https://github.com/home-operations/kopiur/commit/92469fd69b97c8af0a4cba8b75ad94059d36c398))
* **github-action:** update action zizmorcore/zizmor-action (v0.8.1 → v0.9.2) ([#792](https://github.com/home-operations/kopiur/issues/792)) ([69b06e6](https://github.com/home-operations/kopiur/commit/69b06e6e9fe4309e78ce93c66b9978245fbe4d7b))
* **github-action:** update github-actions ([#774](https://github.com/home-operations/kopiur/issues/774)) ([a2df53f](https://github.com/home-operations/kopiur/commit/a2df53fb061e896c94088cdbb8d1e18239cdb889))
* **github-action:** update github-actions ([#787](https://github.com/home-operations/kopiur/issues/787)) ([81d2574](https://github.com/home-operations/kopiur/commit/81d25746790b52ee027b4b4b000a59e10a2a9ffe))
* **github-release:** update release helm-unittest/helm-unittest (v1.2.1 → v1.3.0) ([#800](https://github.com/home-operations/kopiur/issues/800)) ([ed9ff9c](https://github.com/home-operations/kopiur/commit/ed9ff9c54702be4f0dcc8ab9da1c06ba75c8cb25))
* **mise:** update mise tools ([#759](https://github.com/home-operations/kopiur/issues/759)) ([95bb657](https://github.com/home-operations/kopiur/commit/95bb6573810cb4296e929819dd9359b01cd6d7fe))
* **mise:** update mise tools ([#781](https://github.com/home-operations/kopiur/issues/781)) ([ae160e6](https://github.com/home-operations/kopiur/commit/ae160e63f5e2094a599f9d64e8b3dc5b200b095d))
* **mise:** update mise tools ([#793](https://github.com/home-operations/kopiur/issues/793)) ([1dc9f4e](https://github.com/home-operations/kopiur/commit/1dc9f4e85ff9e15a4e4fb8b5f621619d218bbcec))
* **mise:** update tool cosign (3.1.4 → 3.1.5) ([#799](https://github.com/home-operations/kopiur/issues/799)) ([11a4a0f](https://github.com/home-operations/kopiur/commit/11a4a0fcf717451449ff8c331d4586075086132f))
* **mise:** update tool cosign (3.1.5 → 3.1.6) ([#805](https://github.com/home-operations/kopiur/issues/805)) ([4333583](https://github.com/home-operations/kopiur/commit/433358373889671a5f5bb4926fc09a9712f905e5))
* **mise:** update tool kubectl (1.37.2 → 1.37.3) ([#803](https://github.com/home-operations/kopiur/issues/803)) ([c4097a4](https://github.com/home-operations/kopiur/commit/c4097a4baed9dd52be5e94c4a70b6bd4273a87de))
* **mise:** update tool lefthook (2.2.2 → 2.2.3) ([#796](https://github.com/home-operations/kopiur/issues/796)) ([93e7a49](https://github.com/home-operations/kopiur/commit/93e7a496c5e6354d0edc93e3c7b5f9cac371304f))
* **mise:** update tool lefthook (2.2.3 → 2.2.4) ([#807](https://github.com/home-operations/kopiur/issues/807)) ([9ff76ed](https://github.com/home-operations/kopiur/commit/9ff76edcd94b8ac50e9cfbafd91102d2a17f9645))
* **npm:** update dependency @tanstack/react-query (5.108.0 → 5.108.1) ([#770](https://github.com/home-operations/kopiur/issues/770)) ([f08a97b](https://github.com/home-operations/kopiur/commit/f08a97b1d02788d87107971c832bd01a78c89ae7))
* **npm:** update dependency @tanstack/react-query (5.108.1 → 5.108.2) ([#773](https://github.com/home-operations/kopiur/issues/773)) ([93c3850](https://github.com/home-operations/kopiur/commit/93c3850739c3fe50e00ec17b44e054812fed8491))
* **npm:** update dependency @tanstack/router-plugin (1.169.0 → 1.170.0) ([#809](https://github.com/home-operations/kopiur/issues/809)) ([b7f5b15](https://github.com/home-operations/kopiur/commit/b7f5b15a6bfab47e4083cad1ade557a0377aa644))
* **npm:** update dependency @types/node (26.6.10 → 26.6.11) ([#795](https://github.com/home-operations/kopiur/issues/795)) ([b12350b](https://github.com/home-operations/kopiur/commit/b12350b1bcede894e9936fe99d25765380753119))
* **npm:** update dependency astro-mermaid (2.2.0 → 2.2.1) ([#801](https://github.com/home-operations/kopiur/issues/801)) ([b1d340f](https://github.com/home-operations/kopiur/commit/b1d340ff920e2657cc88584772cec430a9c4fb2a))
* **npm:** update dependency eslint (10.15.0 → 10.16.0) ([#804](https://github.com/home-operations/kopiur/issues/804)) ([30ff5f4](https://github.com/home-operations/kopiur/commit/30ff5f4ed979d66033055bd4a3bd534edbb5f0ae))
* **npm:** update dependency lucide-react (1.76.0 → 1.77.0) ([#772](https://github.com/home-operations/kopiur/issues/772)) ([71bef12](https://github.com/home-operations/kopiur/commit/71bef12af120f80194fe7c3cb4f62fd2fb70cb63))
* **npm:** update dependency lucide-react (1.78.0 → 1.79.0) ([#790](https://github.com/home-operations/kopiur/issues/790)) ([138f624](https://github.com/home-operations/kopiur/commit/138f6241a39a53d001c96afaed7dc91adc510297))
* **npm:** update dependency lucide-react (1.82.0 → 1.83.0) ([#806](https://github.com/home-operations/kopiur/issues/806)) ([a31e12d](https://github.com/home-operations/kopiur/commit/a31e12d24a67f7b55168127de48195c998f074a9))
* **npm:** update dependency mermaid (12.3.0 → 12.4.0) ([#802](https://github.com/home-operations/kopiur/issues/802)) ([e824eab](https://github.com/home-operations/kopiur/commit/e824eab6565880dc2ac958cb1ec943a68057ca92))
* **npm:** update dependency pnpm (12.21.0 → 12.23.0) ([#782](https://github.com/home-operations/kopiur/issues/782)) ([6494e56](https://github.com/home-operations/kopiur/commit/6494e561ac871b88df6b8c590f8e17ba9dec5128))
* **npm:** update web ui dependencies ([#783](https://github.com/home-operations/kopiur/issues/783)) ([96ecd9b](https://github.com/home-operations/kopiur/commit/96ecd9b8463ebafe1207fc48781ccb1b45bd9006))
* **npm:** update web ui dependencies ([#785](https://github.com/home-operations/kopiur/issues/785)) ([57b5343](https://github.com/home-operations/kopiur/commit/57b53438a25bcbecf57aee417d7b5c28c8c1fa9e))
* **npm:** update web ui dependencies ([#791](https://github.com/home-operations/kopiur/issues/791)) ([3fd8123](https://github.com/home-operations/kopiur/commit/3fd8123f43a844793bc237a2a23173f08057826a))
* **npm:** update web ui dependencies ([#794](https://github.com/home-operations/kopiur/issues/794)) ([cc66d12](https://github.com/home-operations/kopiur/commit/cc66d12a527fc7d1bed83a52d963efe62067c2bf))
* **npm:** update web ui dependencies ([#797](https://github.com/home-operations/kopiur/issues/797)) ([3a1a726](https://github.com/home-operations/kopiur/commit/3a1a7264d8a978ab8a245ea9e295735c8ca6b9ad))
* **rust:** update crate clap (4.6.8 → 4.6.9) ([#764](https://github.com/home-operations/kopiur/issues/764)) ([5a02356](https://github.com/home-operations/kopiur/commit/5a02356dc1384a78aa386029ec6e78ee502df132))
* **rust:** update crate clap (4.6.9 → 4.6.10) ([#786](https://github.com/home-operations/kopiur/issues/786)) ([b58f940](https://github.com/home-operations/kopiur/commit/b58f9407e1657e5c6dba90049d84ad7fa6d3309f))
* **rust:** update crate constant_time_eq (0.6.1 → 0.6.2) ([#789](https://github.com/home-operations/kopiur/issues/789)) ([e054f73](https://github.com/home-operations/kopiur/commit/e054f73b4af7cee2e996cfe9ee6e816044831046))
* **rust:** update crate http (1.5.0 → 1.6.0) ([#817](https://github.com/home-operations/kopiur/issues/817)) ([3ee454f](https://github.com/home-operations/kopiur/commit/3ee454f53b2b16353216d6f70c29d93fffd493ee))
* **rust:** update crate kube (5.1.0 → 5.2.0) ([#788](https://github.com/home-operations/kopiur/issues/788)) ([8bfd05d](https://github.com/home-operations/kopiur/commit/8bfd05de949bb6142b6cb8b0680077b9f93acc46))
* **rust:** update crate url (2.5.8 → 2.5.9) ([#771](https://github.com/home-operations/kopiur/issues/771)) ([81a2a96](https://github.com/home-operations/kopiur/commit/81a2a9698217c4fa92000ab4fa861c05a41d723c))

## [0.11.2](https://github.com/home-operations/kopiur/compare/0.11.1...0.11.2) (2026-11-20)


### Features

* **controller:** keep a persistent mover cache under central execution ([#761](https://github.com/home-operations/kopiur/issues/761)) ([eab9bfb](https://github.com/home-operations/kopiur/commit/eab9bfbb2d8053c652e6b03eb0ae2957cbaf1f10))


### Continuous Integration

* **e2e:** run every shard at once, split the slow shards, cover the cache lifecycle ([#768](https://github.com/home-operations/kopiur/issues/768)) ([afc21c4](https://github.com/home-operations/kopiur/commit/afc21c41acf9ca37d40cf4ec8b14bb9cfa4f9acd))


### Miscellaneous Chores

* **npm:** update dependency @testing-library/user-event (14.6.12 → 14.6.13) ([#763](https://github.com/home-operations/kopiur/issues/763)) ([2e461b1](https://github.com/home-operations/kopiur/commit/2e461b16245069f86273161b7fa7c179a63937fe))
* **npm:** update dependency astro (7.4.12 → 7.4.13) ([#758](https://github.com/home-operations/kopiur/issues/758)) ([c86d66e](https://github.com/home-operations/kopiur/commit/c86d66e5b38ecef4dfd0e0c6629cfdf3c8545047))
* **npm:** update dependency lucide-react (1.75.0 → 1.76.0) ([#766](https://github.com/home-operations/kopiur/issues/766)) ([7748526](https://github.com/home-operations/kopiur/commit/77485264a8ce77c29100249105ccec2c5ea5c2db))

## [0.11.1](https://github.com/home-operations/kopiur/compare/0.11.0...0.11.1) (2026-11-19)


### Features

* **controller:** run movers in the operator namespace (execution.mode: Central) ([#734](https://github.com/home-operations/kopiur/issues/734)) ([499649c](https://github.com/home-operations/kopiur/commit/499649cc59cd842637934fb8875af91218d763fa))


### Miscellaneous Chores

* **github-action:** update action jdx/mise-action (v5.2.7 → v5.2.8) ([#743](https://github.com/home-operations/kopiur/issues/743)) ([44d5b25](https://github.com/home-operations/kopiur/commit/44d5b2572be3dcdbc3392e7352c359c17dc19433))
* **github-action:** update action jdx/mise-action (v5.2.8 → v5.2.9) ([#756](https://github.com/home-operations/kopiur/issues/756)) ([65cb4fc](https://github.com/home-operations/kopiur/commit/65cb4fc32417d799f1741bfa15c2d9bfeab82174))
* **mise:** install oxfmt from GitHub releases ([#751](https://github.com/home-operations/kopiur/issues/751)) ([50d7e82](https://github.com/home-operations/kopiur/commit/50d7e826586587153f4df8b6beed598fe803be30))
* **mise:** update mise tools ([#746](https://github.com/home-operations/kopiur/issues/746)) ([4841930](https://github.com/home-operations/kopiur/commit/48419302ae31287dad6a5cd033c4172d60d7dc64))
* **mise:** update tool github:oxc-project/oxc (0.75.0 → 0.78.0) ([#753](https://github.com/home-operations/kopiur/issues/753)) ([3dbf691](https://github.com/home-operations/kopiur/commit/3dbf691a14891a7db3a6e2f3f0eec97e57a8daae))
* **npm:** update dependency @tanstack/react-query (5.107.1 → 5.108.0) ([#755](https://github.com/home-operations/kopiur/issues/755)) ([c8d1ef5](https://github.com/home-operations/kopiur/commit/c8d1ef54f729b11d24df76119ccbe2b9d3ff56ad))
* **npm:** update dependency @testing-library/user-event (14.6.10 → 14.6.12) ([#748](https://github.com/home-operations/kopiur/issues/748)) ([bef3c79](https://github.com/home-operations/kopiur/commit/bef3c79070d35ad4bc38de8b7def7eb5c1f1dc1e))
* **npm:** update dependency eslint-plugin-react-refresh (0.5.7 → 0.5.8) ([#747](https://github.com/home-operations/kopiur/issues/747)) ([a97d561](https://github.com/home-operations/kopiur/commit/a97d561e8e0494f3b9b70a714c85ade410578ee9))
* **npm:** update dependency lucide-react (1.73.0 → 1.74.0) ([#754](https://github.com/home-operations/kopiur/issues/754)) ([ddcc546](https://github.com/home-operations/kopiur/commit/ddcc546eddd4429d6fae205ca24942c92e481289))
* **npm:** update dependency typescript-eslint (8.72.2 → 8.73.0) ([#750](https://github.com/home-operations/kopiur/issues/750)) ([ff6673f](https://github.com/home-operations/kopiur/commit/ff6673fa44ab0103d3dba64af6ada5bcb61d7bba))
* **npm:** update web ui dependencies ([#757](https://github.com/home-operations/kopiur/issues/757)) ([cd97ef7](https://github.com/home-operations/kopiur/commit/cd97ef7e8b0045c3674a62fc56c70557601f7476))
* **rust:** update crate bytes (1.12.1 → 1.12.2) ([#752](https://github.com/home-operations/kopiur/issues/752)) ([1473c2c](https://github.com/home-operations/kopiur/commit/1473c2c05bd81141f013d34a7ed3a73b087be065))
* **rust:** update crate clap (4.6.7 → 4.6.8) ([#749](https://github.com/home-operations/kopiur/issues/749)) ([e550387](https://github.com/home-operations/kopiur/commit/e5503879d5c9d19dfd8db9bfc76c1ed2da24afe9))
* **rust:** update crate rand (0.10.3 → 0.10.4) ([#744](https://github.com/home-operations/kopiur/issues/744)) ([fd8af28](https://github.com/home-operations/kopiur/commit/fd8af28834d99fa52518624fe1fbf7147cc3c615))

## [0.11.0](https://github.com/home-operations/kopiur/compare/0.10.21...0.11.0) (2026-11-15)


### ⚠ BREAKING CHANGES

* **controller:** use only the v1 group snapshot API (external-snapshotter 8.6+) ([#739](https://github.com/home-operations/kopiur/issues/739))

### Features

* **controller:** use only the v1 group snapshot API (external-snapshotter 8.6+) ([#739](https://github.com/home-operations/kopiur/issues/739)) ([71e3869](https://github.com/home-operations/kopiur/commit/71e3869935b4ce40d9a04945bf38f734e65577c3))


### Miscellaneous Chores

* **mise:** update tool pnpm (12.18.0 → 12.20.0) ([#737](https://github.com/home-operations/kopiur/issues/737)) ([0e347a9](https://github.com/home-operations/kopiur/commit/0e347a93cd49b327f3b53919b3dd92e2a3807c1a))
* **mise:** update tool rust (1.99.1 → 1.100.0) ([#738](https://github.com/home-operations/kopiur/issues/738)) ([083d3e9](https://github.com/home-operations/kopiur/commit/083d3e9d05ce25e8ff9c1ebf7712e60827a3fd21))
* **npm:** update dependency @astrojs/starlight (0.42.11 → 0.43.1) ([#735](https://github.com/home-operations/kopiur/issues/735)) ([3955fa0](https://github.com/home-operations/kopiur/commit/3955fa0f6f683542cf43bbf5d3d1578ef5d8f9c6))
* **npm:** update dependency jsdom (31.0.0 → 31.0.1) ([#733](https://github.com/home-operations/kopiur/issues/733)) ([c447ef7](https://github.com/home-operations/kopiur/commit/c447ef7f54915306c560124b1af31fccb4e01bdb))
* **npm:** update dependency lucide-react (1.72.0 → 1.73.0) ([#742](https://github.com/home-operations/kopiur/issues/742)) ([149f9db](https://github.com/home-operations/kopiur/commit/149f9dbff7785aa9d0fd0de507dc3ed1a0947ffe))
* **npm:** update dependency pnpm (12.18.0 → 12.21.0) ([#741](https://github.com/home-operations/kopiur/issues/741)) ([d609190](https://github.com/home-operations/kopiur/commit/d6091905291dbf8c54fb5a1909b4a49c529e1a6f))
* **npm:** update web ui dependencies ([#736](https://github.com/home-operations/kopiur/issues/736)) ([66a63b1](https://github.com/home-operations/kopiur/commit/66a63b17a36f95d8ad2e75936751ac9a07c38ac2))

## [0.10.21](https://github.com/home-operations/kopiur/compare/0.10.20...0.10.21) (2026-11-13)


### Bug Fixes

* **creds:** honor a custom encryption.passwordSecretRef.key in every kopia pod ([#725](https://github.com/home-operations/kopiur/issues/725)) ([#730](https://github.com/home-operations/kopiur/issues/730)) ([1b2d209](https://github.com/home-operations/kopiur/commit/1b2d209109faa81fb5b83f8d6dd50b39b7008885))


### Miscellaneous Chores

* **mise:** update tool node (26.13.0 → v26.13.1) ([#727](https://github.com/home-operations/kopiur/issues/727)) ([220923e](https://github.com/home-operations/kopiur/commit/220923e41219e35d37cfdd52d816488edc3e67e5))
* **mise:** update tool yq (4.54.2 → 4.54.3) ([#722](https://github.com/home-operations/kopiur/issues/722)) ([5d90ddc](https://github.com/home-operations/kopiur/commit/5d90ddcbdc88099fa37b8cba6cd263ce28281d9f))
* **npm:** update dependency @astrojs/starlight (0.42.10 → 0.42.11) ([#731](https://github.com/home-operations/kopiur/issues/731)) ([95fc265](https://github.com/home-operations/kopiur/commit/95fc26553d68d1914de2cd80b815ebf78b1c91fe))
* **npm:** update dependency @testing-library/user-event (14.6.9 → 14.6.10) ([#729](https://github.com/home-operations/kopiur/issues/729)) ([7c3a889](https://github.com/home-operations/kopiur/commit/7c3a889c5afdbf22760102a9f7b08d2945bd4b97))
* **npm:** update dependency astro (7.4.10 → 7.4.11) ([#728](https://github.com/home-operations/kopiur/issues/728)) ([76b90e8](https://github.com/home-operations/kopiur/commit/76b90e832922a6a46c87cd24c8d39d629cb29bb2))
* **npm:** update dependency lucide-react (1.71.0 → 1.72.0) ([#724](https://github.com/home-operations/kopiur/issues/724)) ([d28f824](https://github.com/home-operations/kopiur/commit/d28f824106d248ca4379b816dce256571bbe1699))
* **rust:** update crate kube (5.0.0 → 5.1.0) ([#726](https://github.com/home-operations/kopiur/issues/726)) ([fe34a2f](https://github.com/home-operations/kopiur/commit/fe34a2f0b33912fe3bdd82802c49e89a4f8d1caa))

## [0.10.20](https://github.com/home-operations/kopiur/compare/0.10.19...0.10.20) (2026-11-12)


### Miscellaneous Chores

* **npm:** update dependency astro (7.4.8 → 7.4.10) ([#719](https://github.com/home-operations/kopiur/issues/719)) ([4b999c2](https://github.com/home-operations/kopiur/commit/4b999c2e52f36c658a1868d2889193183666d74d))
* **npm:** update dependency jsdom (30.1.3 → 31.0.0) ([#685](https://github.com/home-operations/kopiur/issues/685)) ([cf923f3](https://github.com/home-operations/kopiur/commit/cf923f3ba96bc9176a2b4210df985ae53818326a))
* **npm:** update dependency vite (8.3.7 → 8.3.8) ([#721](https://github.com/home-operations/kopiur/issues/721)) ([2e35f10](https://github.com/home-operations/kopiur/commit/2e35f10170298849699eeed20d4f04aac2a7a114))
* **rust:** update crate axum-server (0.8.0 → 0.9.2) ([#684](https://github.com/home-operations/kopiur/issues/684)) ([187ed79](https://github.com/home-operations/kopiur/commit/187ed79224686644f21b6b581f431c94463b3445))

## [0.10.19](https://github.com/home-operations/kopiur/compare/0.10.18...0.10.19) (2026-11-11)


### Features

* **cache:** size kopia cache budgets from capacity; grow persistent cache PVCs ([#707](https://github.com/home-operations/kopiur/issues/707)) ([96d77c8](https://github.com/home-operations/kopiur/commit/96d77c841724fbdbd940edc84cedc09b3462c65a))
* **policy:** forceHashPercent for in-place writers + kopia flag-coverage ratchet ([#708](https://github.com/home-operations/kopiur/issues/708)) ([#717](https://github.com/home-operations/kopiur/issues/717)) ([5becf1c](https://github.com/home-operations/kopiur/commit/5becf1c20c8d8e301533cf90565ea6f6a2fa9476))
* **restore:** partial, in-place restore of selected paths ([#704](https://github.com/home-operations/kopiur/issues/704)) ([a6ba6a8](https://github.com/home-operations/kopiur/commit/a6ba6a84b259d7cbface975eb14e2ea24e1cd1c3))


### Bug Fixes

* **cache:** [#707](https://github.com/home-operations/kopiur/issues/707) review follow-ups — bounded small caches, pending resizes, replication caches ([#714](https://github.com/home-operations/kopiur/issues/714)) ([5d984f1](https://github.com/home-operations/kopiur/commit/5d984f1f88b97b9b89d7d44f6cb6c275a1bfc5ff))
* **doctor:** CLI and console agree; bound failed manual runs; in-deadline staging waits are Normal ([#703](https://github.com/home-operations/kopiur/issues/703)) ([05d7a0f](https://github.com/home-operations/kopiur/commit/05d7a0f0ae70291a792ded4f392d059cfc1fdcc5))
* **doctor:** newest warnings survive the cap; never advise deleting a failed run that owns a backup ([#712](https://github.com/home-operations/kopiur/issues/712)) ([beda4cb](https://github.com/home-operations/kopiur/commit/beda4cb2019fc50dcbe2f60fd108fbf996273efd))
* honor repository suspend everywhere, fix replication suspended state and per-source size chart ([#689](https://github.com/home-operations/kopiur/issues/689)) ([#706](https://github.com/home-operations/kopiur/issues/706)) ([0ab7bd2](https://github.com/home-operations/kopiur/commit/0ab7bd2a8c438a6599d71039d830caaea27a2a12))
* **mover:** count cached files in quick-verify stats.files ([#702](https://github.com/home-operations/kopiur/issues/702)) ([13ef1e4](https://github.com/home-operations/kopiur/commit/13ef1e491bd3827c4adae41375eb5a7da56079f8))
* **mover:** replace the per-source kopia policy instead of merging into it ([#700](https://github.com/home-operations/kopiur/issues/700)) ([e58426d](https://github.com/home-operations/kopiur/commit/e58426dba1770845f4cd3ae94aa52ffc716b4835))
* **mover:** restores from filesystem repositories fail intermittently — connect kopia --readonly to match the read-only mount ([#715](https://github.com/home-operations/kopiur/issues/715)) ([09fe130](https://github.com/home-operations/kopiur/commit/09fe130510bad40666049c8a25582ae135c50d29))
* **restore:** fail closed on movers without partial restore; keep path spaces ([#713](https://github.com/home-operations/kopiur/issues/713)) ([8315ad0](https://github.com/home-operations/kopiur/commit/8315ad0a5e65cca77392bac6d33bc9fd80a87874))
* **webhook:** admit references to repositories that do not exist yet ([#705](https://github.com/home-operations/kopiur/issues/705)) ([83f44d7](https://github.com/home-operations/kopiur/commit/83f44d7411ffff3dd959db1740c738c3a9441c9f))


### Continuous Integration

* **e2e:** move the [#464](https://github.com/home-operations/kopiur/issues/464) inherit-hold scenarios out of reshape-core into their own shard ([#716](https://github.com/home-operations/kopiur/issues/716)) ([3f07635](https://github.com/home-operations/kopiur/commit/3f07635014637e3f94efb6ffc60c77397740367d))


### Miscellaneous Chores

* **github-action:** update action jdx/mise-action (v5.2.6 → v5.2.7) ([#701](https://github.com/home-operations/kopiur/issues/701)) ([13078e6](https://github.com/home-operations/kopiur/commit/13078e6e4a64951051170ff179535cbf001ed8c3))
* **github-action:** update github-actions ([#694](https://github.com/home-operations/kopiur/issues/694)) ([9d3b6de](https://github.com/home-operations/kopiur/commit/9d3b6de2eb3ca6e65494e2afd6f0c5f918b5f084))
* **mise:** update tool promtool (3.15.1 → 3.16.0) ([#697](https://github.com/home-operations/kopiur/issues/697)) ([6fb33e4](https://github.com/home-operations/kopiur/commit/6fb33e4de6d92af4a02a53bf1ffa708515f5055c))
* **mise:** update tool yq (4.54.1 → 4.54.2) ([#698](https://github.com/home-operations/kopiur/issues/698)) ([983ac1e](https://github.com/home-operations/kopiur/commit/983ac1ea1da818a628b42cf1771affac1e9378fe))
* **npm:** update dependency @tanstack/router-plugin (1.168.48 → 1.169.0) ([#699](https://github.com/home-operations/kopiur/issues/699)) ([e47448d](https://github.com/home-operations/kopiur/commit/e47448dd6c4e18bb69c837d0e74efd3d36db662a))
* **npm:** update dependency @vitejs/plugin-react (6.2.1 → 6.3.0) ([#709](https://github.com/home-operations/kopiur/issues/709)) ([fbd0955](https://github.com/home-operations/kopiur/commit/fbd0955726eb971349619a94320728eae5a0780c))
* **npm:** update dependency vite (8.3.6 → 8.3.7) ([#710](https://github.com/home-operations/kopiur/issues/710)) ([1c5c7f6](https://github.com/home-operations/kopiur/commit/1c5c7f6591a7bc2a46bd4887a99c53ffba328fbe))
* **npm:** update web ui dependencies ([#711](https://github.com/home-operations/kopiur/issues/711)) ([4321e80](https://github.com/home-operations/kopiur/commit/4321e80eabac9a5d3df9932176bafc786da41096))
* **rust:** update crate rust-embed (8.13.0 → 8.14.0) ([#718](https://github.com/home-operations/kopiur/issues/718)) ([9f1e9cf](https://github.com/home-operations/kopiur/commit/9f1e9cf72894a797efb478b6c864dc9fe26b7be0))

## [0.10.18](https://github.com/home-operations/kopiur/compare/0.10.17...0.10.18) (2026-11-08)


### Bug Fixes

* **staging:** snapshot statically-provisioned CSI volumes without a StorageClass ([#691](https://github.com/home-operations/kopiur/issues/691)) ([d7309c6](https://github.com/home-operations/kopiur/commit/d7309c6209af8018e58b008fdec3a30f80a8b647))


### Continuous Integration

* replace the shared workflow-lint action with zizmor-action ([a303eb9](https://github.com/home-operations/kopiur/commit/a303eb9ebf0690a87fc6b78c89a80eed93c0ddfb))


### Miscellaneous Chores

* **github-action:** update action jdx/mise-action (v5.2.4 → v5.2.5) ([#666](https://github.com/home-operations/kopiur/issues/666)) ([64cef55](https://github.com/home-operations/kopiur/commit/64cef55b465d0c75c3b191a5447d7c0bf6900370))
* **github-action:** update github-actions ([#678](https://github.com/home-operations/kopiur/issues/678)) ([4b9a76b](https://github.com/home-operations/kopiur/commit/4b9a76b794a384150fb862500eb04ce2d1f63aa3))
* **mise:** update mise tools ([#680](https://github.com/home-operations/kopiur/issues/680)) ([6924541](https://github.com/home-operations/kopiur/commit/6924541533a43c260884bfbcb43a671d425759c9))
* **mise:** update tool pnpm (12.17.0 → 12.18.0) ([#692](https://github.com/home-operations/kopiur/issues/692)) ([8c8dc09](https://github.com/home-operations/kopiur/commit/8c8dc09616bb03a9a34d3b62466ec898bca109b3))
* **npm:** update dependency @astrojs/starlight (0.42.9 → 0.42.10) ([#690](https://github.com/home-operations/kopiur/issues/690)) ([ca8418c](https://github.com/home-operations/kopiur/commit/ca8418cbc895948031e710c8109c0b0f90537e8e))
* **npm:** update dependency @tanstack/react-query (5.105.1 → 5.105.2) ([#669](https://github.com/home-operations/kopiur/issues/669)) ([4292ea6](https://github.com/home-operations/kopiur/commit/4292ea6a353091e130b94bbd0662f0f3e1c344a9))
* **npm:** update dependency @tanstack/react-query (5.105.2 → 5.105.3) ([#672](https://github.com/home-operations/kopiur/issues/672)) ([61ab391](https://github.com/home-operations/kopiur/commit/61ab391cf6f1c08d2aea7122f0abc9749a0911ab))
* **npm:** update dependency @tanstack/react-query (5.106.1 → 5.107.1) ([#693](https://github.com/home-operations/kopiur/issues/693)) ([7d054bb](https://github.com/home-operations/kopiur/commit/7d054bbdcdca71354d2965b7d65bdfc8653e053c))
* **npm:** update dependency @vitejs/plugin-react (6.1.2 → 6.2.1) ([#667](https://github.com/home-operations/kopiur/issues/667)) ([b16017e](https://github.com/home-operations/kopiur/commit/b16017e3fac8806a677499a89f0f1ebb39b73af1))
* **npm:** update dependency astro (7.4.4 → 7.4.5) ([#670](https://github.com/home-operations/kopiur/issues/670)) ([c5fef60](https://github.com/home-operations/kopiur/commit/c5fef60ddd5ea9238757be0f2732e9c283406f7b))
* **npm:** update dependency astro (7.4.5 → 7.4.6) ([#683](https://github.com/home-operations/kopiur/issues/683)) ([ef43627](https://github.com/home-operations/kopiur/commit/ef4362768455543cd7ba86944c7b0d7b5079f785))
* **npm:** update dependency astro (7.4.6 → 7.4.7) ([#687](https://github.com/home-operations/kopiur/issues/687)) ([6513e91](https://github.com/home-operations/kopiur/commit/6513e91d65699370bb7a88505fe43addf2179c74))
* **npm:** update dependency lucide-react (1.66.0 → 1.67.0) ([#673](https://github.com/home-operations/kopiur/issues/673)) ([93b40f7](https://github.com/home-operations/kopiur/commit/93b40f7a6667621c12430e87ca3d619c0ab170fb))
* **npm:** update dependency lucide-react (1.67.0 → 1.68.0) ([#676](https://github.com/home-operations/kopiur/issues/676)) ([f0567c9](https://github.com/home-operations/kopiur/commit/f0567c95409315f4af0f433f2702236f48168b92))
* **npm:** update dependency lucide-react (1.69.0 → 1.70.0) ([#688](https://github.com/home-operations/kopiur/issues/688)) ([4cc7180](https://github.com/home-operations/kopiur/commit/4cc71800d7a85aeef946dcc4ed0e14ed5dd6e47e))
* **npm:** update dependency mermaid (12.2.0 → 12.3.0) ([#674](https://github.com/home-operations/kopiur/issues/674)) ([b50d0a9](https://github.com/home-operations/kopiur/commit/b50d0a94220cab4657991d81ea28972afc3370db))
* **npm:** update dependency vitest (5.0.5 → 5.1.0) ([#671](https://github.com/home-operations/kopiur/issues/671)) ([13ce82a](https://github.com/home-operations/kopiur/commit/13ce82a8f63a17b0ab2574ade8807cdbcc810c5d))
* **npm:** update web ui dependencies ([#664](https://github.com/home-operations/kopiur/issues/664)) ([23e4d58](https://github.com/home-operations/kopiur/commit/23e4d58c9161ca951bd1261d06787540cbeec5b0))
* **npm:** update web ui dependencies ([#679](https://github.com/home-operations/kopiur/issues/679)) ([b947213](https://github.com/home-operations/kopiur/commit/b947213d04f1c9fe8a73786f3f1fc279f2ec04a3))
* **npm:** update web ui dependencies ([#682](https://github.com/home-operations/kopiur/issues/682)) ([8bc4fd3](https://github.com/home-operations/kopiur/commit/8bc4fd390c4d853b3de2322d40d392c21832d6c5))

## [0.10.17](https://github.com/home-operations/kopiur/compare/0.10.16...0.10.17) (2026-11-01)


### Features

* **npm:** update dependency @tanstack/react-query (5.104.5 → 5.105.0) ([#640](https://github.com/home-operations/kopiur/issues/640)) ([e0cd382](https://github.com/home-operations/kopiur/commit/e0cd3820c9e64ecf7c3a0cb289fd81f5130605bb))
* **npm:** update dependency lucide-react (1.60.0 → 1.61.0) ([#625](https://github.com/home-operations/kopiur/issues/625)) ([dac1afb](https://github.com/home-operations/kopiur/commit/dac1afba1b8f37f703b558c8bb338405b4831933))
* **npm:** update dependency pnpm (12.14.0 → 12.15.0) ([#629](https://github.com/home-operations/kopiur/issues/629)) ([2333af8](https://github.com/home-operations/kopiur/commit/2333af81ee7c8d08f14750be8e05089b051f8697))
* **npm:** update web ui dependencies ([#604](https://github.com/home-operations/kopiur/issues/604)) ([2de0eef](https://github.com/home-operations/kopiur/commit/2de0eef3a6489ec859bb3da2253ae7ea412eec81))
* **npm:** update web ui dependencies ([#606](https://github.com/home-operations/kopiur/issues/606)) ([c7056e1](https://github.com/home-operations/kopiur/commit/c7056e12c3bb782b3b8bf605dd83fad3ab1a3bc3))
* **npm:** update web ui dependencies ([#621](https://github.com/home-operations/kopiur/issues/621)) ([107f22f](https://github.com/home-operations/kopiur/commit/107f22f0aba4bf102bdcbd12771b22cf654a3c8c))
* **rust:** update crate rust-embed (8.12.0 → 8.13.0) ([#610](https://github.com/home-operations/kopiur/issues/610)) ([77e4cd4](https://github.com/home-operations/kopiur/commit/77e4cd4318bb2999ecd2b2a00587ee823bf714a8))
* **rust:** update crate tokio (1.53.3 → 1.54.1) ([#633](https://github.com/home-operations/kopiur/issues/633)) ([0d843ca](https://github.com/home-operations/kopiur/commit/0d843ca350150cbf4288d84cc306533b096b55af))


### Bug Fixes

* **container:** update image busybox (fd7dc98 → a46257e) ([#639](https://github.com/home-operations/kopiur/issues/639)) ([078ca97](https://github.com/home-operations/kopiur/commit/078ca97e41ba1916bb9aa65fefbb4458806ed623))
* **controller:** bound Snapshot capture Job names ([#623](https://github.com/home-operations/kopiur/issues/623)) ([fdc6775](https://github.com/home-operations/kopiur/commit/fdc677579e81f08010ed97aca8e4e6642a9978b1))
* **deps:** update webpki crates to clear emSign advisories ([#660](https://github.com/home-operations/kopiur/issues/660)) ([db4f52b](https://github.com/home-operations/kopiur/commit/db4f52b8e0b65e55b3f682f6bbebe5c0575b74df))
* **npm:** update dependency @tanstack/react-query (5.104.4 → 5.104.5) ([#615](https://github.com/home-operations/kopiur/issues/615)) ([52ba37c](https://github.com/home-operations/kopiur/commit/52ba37c3f9e06e775bb78b3f7d9cc72e39d67007))
* **npm:** update dependency vite (8.3.4 → 8.3.5) ([#626](https://github.com/home-operations/kopiur/issues/626)) ([f7e4799](https://github.com/home-operations/kopiur/commit/f7e4799d6c9b83d0ae22268591578444242457fe))
* **npm:** update web ui dependencies ([#635](https://github.com/home-operations/kopiur/issues/635)) ([d593ff2](https://github.com/home-operations/kopiur/commit/d593ff21e33ac30ab7909ee97fe1f65ba86184cc))
* **release:** generate the brew cask hook with install_steps ([#653](https://github.com/home-operations/kopiur/issues/653)) ([27b8979](https://github.com/home-operations/kopiur/commit/27b89791c89226ce1d978d8f7b8aef78309ae530))
* **rust:** update crate libc (0.2.190 → 0.2.191) ([#607](https://github.com/home-operations/kopiur/issues/607)) ([5f9b6c7](https://github.com/home-operations/kopiur/commit/5f9b6c7b895848e27c1b9977c3d3b3f5c6aafa74))


### Documentation

* build the docs site with Astro Starlight instead of MkDocs ([#638](https://github.com/home-operations/kopiur/issues/638)) ([a33ad9d](https://github.com/home-operations/kopiur/commit/a33ad9d76b9f16ac18abd477151bc6276318a022))


### Tests

* **kopia:** fix the fake_shim ETXTBSY flake ([#663](https://github.com/home-operations/kopiur/issues/663)) ([96abd43](https://github.com/home-operations/kopiur/commit/96abd4355699040bcd357a0371ec571db4594cac))


### Continuous Integration

* mark issues and PRs stale after 180 days, close 14 days later ([4d56020](https://github.com/home-operations/kopiur/commit/4d560201750299b47b0d3818d6e540f1d982e9ad))


### Miscellaneous Chores

* **github-action:** update action docker/github-builder (v1.18.0 → v1.18.1) ([#630](https://github.com/home-operations/kopiur/issues/630)) ([4a26a64](https://github.com/home-operations/kopiur/commit/4a26a6409c1de8a5bcc1fd9ebf27394d14e939cf))
* **github-action:** update action docker/login-action (v4.6.0 → v4.7.0) ([#636](https://github.com/home-operations/kopiur/issues/636)) ([c1eeeae](https://github.com/home-operations/kopiur/commit/c1eeeaee12e53775df057e086111a8158bb8817c))
* **github-action:** update action jdx/mise-action (v5.1.2 → v5.2.0) ([#608](https://github.com/home-operations/kopiur/issues/608)) ([d20af54](https://github.com/home-operations/kopiur/commit/d20af5403d65e2a5eb4cbc438dc6104850254cb3))
* **github-action:** update action jdx/mise-action (v5.2.1 → v5.2.2) ([#627](https://github.com/home-operations/kopiur/issues/627)) ([80540c1](https://github.com/home-operations/kopiur/commit/80540c153293511f454c9fff7e55e8515c1e6fda))
* **github-action:** update action jdx/mise-action (v5.2.2 → v5.2.3) ([#637](https://github.com/home-operations/kopiur/issues/637)) ([38c7e54](https://github.com/home-operations/kopiur/commit/38c7e547fdad42600a2202cc49cd6b271e8f0b89))
* **github-action:** update action jdx/mise-action (v5.2.3 → v5.2.4) ([#647](https://github.com/home-operations/kopiur/issues/647)) ([c32bdf8](https://github.com/home-operations/kopiur/commit/c32bdf8f10c7846dbc9647edefdb41a186a61afd))
* **github-action:** update action swatinem/rust-cache (v2.9.2 → v2.9.3) ([#622](https://github.com/home-operations/kopiur/issues/622)) ([9774b68](https://github.com/home-operations/kopiur/commit/9774b6868320d2640e261ca878c0cd23ffa8f496))
* **github-action:** update github-actions ([#619](https://github.com/home-operations/kopiur/issues/619)) ([87fb0e5](https://github.com/home-operations/kopiur/commit/87fb0e52b83a671f19ed7f42733e93c1d28b1f5b))
* **mise:** update mise tools ([#602](https://github.com/home-operations/kopiur/issues/602)) ([d30b286](https://github.com/home-operations/kopiur/commit/d30b286ac46f7a4492aa649b1a9a8c451ad801a5))
* **mise:** update mise tools ([#605](https://github.com/home-operations/kopiur/issues/605)) ([8e54a46](https://github.com/home-operations/kopiur/commit/8e54a466e7a3157045dfd5b86c80de05461726c6))
* **mise:** update mise tools ([#624](https://github.com/home-operations/kopiur/issues/624)) ([a1b0214](https://github.com/home-operations/kopiur/commit/a1b021481e7c7ff179410d9b0b1e7190725d0b60))
* **mise:** update tool aqua:astral-sh/uv (0.13.1 → 0.13.2) ([#616](https://github.com/home-operations/kopiur/issues/616)) ([16e9d19](https://github.com/home-operations/kopiur/commit/16e9d1932550287c5059bdd97b6ef960db1664be))
* **mise:** update tool aqua:astral-sh/uv (0.13.2 → 0.13.3) ([#618](https://github.com/home-operations/kopiur/issues/618)) ([7b9cb4b](https://github.com/home-operations/kopiur/commit/7b9cb4b976c5d293a582c5f6ed1905fecd71772e))
* **mise:** update tool aqua:astral-sh/uv (0.13.4 → 0.13.5) ([#632](https://github.com/home-operations/kopiur/issues/632)) ([bfb6ba9](https://github.com/home-operations/kopiur/commit/bfb6ba98035854053c52cf6d6be3277a18062831))
* **mise:** update tool aqua:dadav/helm-schema (0.23.5 → 0.24.0) ([#614](https://github.com/home-operations/kopiur/issues/614)) ([38cbfd6](https://github.com/home-operations/kopiur/commit/38cbfd69af4eb94b6bb476418b73571e5519ecda))
* **mise:** update tool kubectl (1.37.1 → 1.37.2) ([#655](https://github.com/home-operations/kopiur/issues/655)) ([26cd9e3](https://github.com/home-operations/kopiur/commit/26cd9e3576a1be37767bfb70e59c3ae9b34b1649))
* **mise:** update tool node (24.21.0 → v24.22.0) ([#609](https://github.com/home-operations/kopiur/issues/609)) ([54dd5d2](https://github.com/home-operations/kopiur/commit/54dd5d256d6a78ac5c36d8de053db434df23ba60))
* **mise:** update tool node (24.22.0 → v24.22.1) ([#617](https://github.com/home-operations/kopiur/issues/617)) ([f332981](https://github.com/home-operations/kopiur/commit/f3329812b5add92ccb10b4de32a3adfd2488dd9f))
* **mise:** update tool node (24.22.1 → v24.22.2) ([#642](https://github.com/home-operations/kopiur/issues/642)) ([1977255](https://github.com/home-operations/kopiur/commit/1977255aa4ad2ec1a48490b60c2f27c9c41f7adf))
* **mise:** update tool node (24.22.2 → v26.13.0) ([#654](https://github.com/home-operations/kopiur/issues/654)) ([4fd0786](https://github.com/home-operations/kopiur/commit/4fd07864da5f5d0f7f52b9ed4def267cb1cf9346))
* **mise:** update tool oxfmt (0.73.0 → 0.74.0) ([#620](https://github.com/home-operations/kopiur/issues/620)) ([bdba9e5](https://github.com/home-operations/kopiur/commit/bdba9e5253b406a7a8ff9e558cfa84054b32a78a))
* **mise:** update tool oxfmt (0.74.0 → 0.75.0) ([#648](https://github.com/home-operations/kopiur/issues/648)) ([aecea93](https://github.com/home-operations/kopiur/commit/aecea93096ce0d07cfd2247f69290699760c96f8))
* **mise:** update tool pnpm (12.14.0 → 12.15.0) ([#628](https://github.com/home-operations/kopiur/issues/628)) ([f057c9d](https://github.com/home-operations/kopiur/commit/f057c9d091b1d699cfc13e1993d1be650ec07a1a))
* **mise:** update tool pnpm (12.15.0 → 12.16.0) ([#643](https://github.com/home-operations/kopiur/issues/643)) ([73cc5e3](https://github.com/home-operations/kopiur/commit/73cc5e300aea3a6c3c55eb73c69516eb8763f94d))
* **mise:** update tool pnpm (12.16.0 → 12.16.1) ([#651](https://github.com/home-operations/kopiur/issues/651)) ([4defe55](https://github.com/home-operations/kopiur/commit/4defe555d4370668b424d463dc12da18429b7c22))
* **mise:** update tool promtool (3.15.0 → 3.15.1) ([#631](https://github.com/home-operations/kopiur/issues/631)) ([d0dc2ff](https://github.com/home-operations/kopiur/commit/d0dc2ff3442710ee0296f3c2d3c8863d08c10295))
* **mise:** update tool rust (1.98.1 → 1.99.1) ([#568](https://github.com/home-operations/kopiur/issues/568)) ([a5433e6](https://github.com/home-operations/kopiur/commit/a5433e6a67c11a7c2e2e4f630fa90c042e4ab760))
* **npm:** update dependency lucide-react (1.61.0 → 1.62.0) ([#649](https://github.com/home-operations/kopiur/issues/649)) ([2cd26d9](https://github.com/home-operations/kopiur/commit/2cd26d9794eb9608a3e337f3bf5d6e5be3b1d227))
* **npm:** update dependency lucide-react (1.62.0 → 1.63.0) ([#656](https://github.com/home-operations/kopiur/issues/656)) ([36d5f1a](https://github.com/home-operations/kopiur/commit/36d5f1a2bf5f148942086d4b12372322167d4eef))
* **npm:** update dependency lucide-react (1.65.0 → 1.66.0) ([#661](https://github.com/home-operations/kopiur/issues/661)) ([842e083](https://github.com/home-operations/kopiur/commit/842e083d433448b1affc720c270d8a96fe5fb1fa))
* **npm:** update dependency pnpm (12.15.0 → 12.16.0) ([#644](https://github.com/home-operations/kopiur/issues/644)) ([bdf5572](https://github.com/home-operations/kopiur/commit/bdf55721723ab8fd3cbd508add91966c683e7d28))
* **npm:** update dependency pnpm (12.16.0 → 12.16.1) ([#652](https://github.com/home-operations/kopiur/issues/652)) ([9e2b220](https://github.com/home-operations/kopiur/commit/9e2b2207576b80f4e767fcc0dd285d0eda12f88b))
* **npm:** update dependency typescript-eslint (8.72.0 → 8.72.1) ([#641](https://github.com/home-operations/kopiur/issues/641)) ([0317165](https://github.com/home-operations/kopiur/commit/03171654b4c668d56a51fd3875176e093bb668c3))
* **npm:** update web ui dependencies ([#658](https://github.com/home-operations/kopiur/issues/658)) ([a09abc3](https://github.com/home-operations/kopiur/commit/a09abc33b90d4710f16019edea5d6bf88932783f))
* **renovate:** extend the org preset from home-operations/.github ([a4ea1d9](https://github.com/home-operations/kopiur/commit/a4ea1d958cc347b0097c66a6e0e7f97001da3cbe))
* **renovate:** pin croner below 4 and cel below 0.15 ([#659](https://github.com/home-operations/kopiur/issues/659)) ([1926c38](https://github.com/home-operations/kopiur/commit/1926c3893a2b0ab78df525ba191bacac875f0e92))
* **renovate:** pin k8s-openapi below 0.29 until kube supports it ([#657](https://github.com/home-operations/kopiur/issues/657)) ([6d00af9](https://github.com/home-operations/kopiur/commit/6d00af9621d6fb7aa45c44ec84ceb1dcdce8d8ad))
* **rust:** update crate kube (4.2.0 → 5.0.0) ([#662](https://github.com/home-operations/kopiur/issues/662)) ([3586899](https://github.com/home-operations/kopiur/commit/35868995f527f625bf09684c16815324065851fe))
* **rust:** update crate serde-saphyr (1.3.0 → 2.0.0) ([#612](https://github.com/home-operations/kopiur/issues/612)) ([56f0b54](https://github.com/home-operations/kopiur/commit/56f0b54a9a96fe9a75526fe9c686417d396f57e4))

## [0.10.16](https://github.com/home-operations/kopiur/compare/0.10.15...0.10.16) (2026-10-18)


### Features

* **npm:** update web ui dependencies ([#595](https://github.com/home-operations/kopiur/issues/595)) ([c5dd711](https://github.com/home-operations/kopiur/commit/c5dd7116b16767e1a9d6267f0cc46d86baaf182e))
* **npm:** update web ui dependencies ([#599](https://github.com/home-operations/kopiur/issues/599)) ([b9bfd5a](https://github.com/home-operations/kopiur/commit/b9bfd5affe33f642925580e051b49bd403ebd512))


### Bug Fixes

* **npm:** update web ui dependencies ([#590](https://github.com/home-operations/kopiur/issues/590)) ([dd40d67](https://github.com/home-operations/kopiur/commit/dd40d67a0722c0487a73cb55f04d19442956231c))
* resolve open issues ([#584](https://github.com/home-operations/kopiur/issues/584) [#583](https://github.com/home-operations/kopiur/issues/583) [#582](https://github.com/home-operations/kopiur/issues/582) [#579](https://github.com/home-operations/kopiur/issues/579) [#571](https://github.com/home-operations/kopiur/issues/571) [#552](https://github.com/home-operations/kopiur/issues/552) [#547](https://github.com/home-operations/kopiur/issues/547) [#546](https://github.com/home-operations/kopiur/issues/546) [#545](https://github.com/home-operations/kopiur/issues/545) [#194](https://github.com/home-operations/kopiur/issues/194)) ([#598](https://github.com/home-operations/kopiur/issues/598)) ([1953404](https://github.com/home-operations/kopiur/commit/1953404e2764e5f59c8c1b1f092b2af765912c96))
* **rust:** update crate schemars (1.2.2 → 1.2.3) ([#592](https://github.com/home-operations/kopiur/issues/592)) ([c5e5982](https://github.com/home-operations/kopiur/commit/c5e5982553bd188bb69b653088bce2c09b461c0c))
* **rust:** update crate serde_json (1.0.152 → 1.0.154) ([#593](https://github.com/home-operations/kopiur/issues/593)) ([b3d9e66](https://github.com/home-operations/kopiur/commit/b3d9e66b7b580b11603469212f0941f4d8d435be))
* **rust:** update crate tokio (1.53.2 → 1.53.3) ([#596](https://github.com/home-operations/kopiur/issues/596)) ([4ce5b43](https://github.com/home-operations/kopiur/commit/4ce5b431c2c4b56302f785f15a8e953425b851e8))
* **rust:** update opentelemetry (0.33.0 → 0.33.1) ([#597](https://github.com/home-operations/kopiur/issues/597)) ([a200a6b](https://github.com/home-operations/kopiur/commit/a200a6b451191249a1482358a2a118ef7b820e41))


### Miscellaneous Chores

* **github-action:** update github-actions ([#600](https://github.com/home-operations/kopiur/issues/600)) ([3cfd2a3](https://github.com/home-operations/kopiur/commit/3cfd2a35e622fd591d46932d1f75d47f5783b9df))
* **mise:** update mise tools ([#594](https://github.com/home-operations/kopiur/issues/594)) ([333677e](https://github.com/home-operations/kopiur/commit/333677e1d94bc8073ec470ccfaa2c8e0811d0fd7))
* **mise:** update tool helm (4.3.0 → 4.3.1) ([#601](https://github.com/home-operations/kopiur/issues/601)) ([383b99d](https://github.com/home-operations/kopiur/commit/383b99d0ed6a894f12673e50670eaf0b9adbfa24))

## [0.10.15](https://github.com/home-operations/kopiur/compare/0.10.14...0.10.15) (2026-10-15)


### Features

* **npm:** update web ui dependencies ([#585](https://github.com/home-operations/kopiur/issues/585)) ([b8dd62f](https://github.com/home-operations/kopiur/commit/b8dd62f4c8c991c4684a5c2b0725922e5e6c35c8))


### Bug Fixes

* remove zero-width space from comment ([#589](https://github.com/home-operations/kopiur/issues/589)) ([f73e778](https://github.com/home-operations/kopiur/commit/f73e7788d538e83725caaae2ece9b751440172c2))
* **rust:** update crate serde_json (1.0.151 → 1.0.152) ([#587](https://github.com/home-operations/kopiur/issues/587)) ([0b0b867](https://github.com/home-operations/kopiur/commit/0b0b86784a1c6b4010aa806715ae8553d96b1712))
* **rust:** update crate tokio-util (0.7.19 → 0.7.20) ([#588](https://github.com/home-operations/kopiur/issues/588)) ([c523f55](https://github.com/home-operations/kopiur/commit/c523f55443510298a3d0bba9023a2c2f7d894bf0))


### Continuous Integration

* **release:** publish the kubectl plugin to krew-index via krew-release-bot ([#570](https://github.com/home-operations/kopiur/issues/570)) ([659bf29](https://github.com/home-operations/kopiur/commit/659bf29a3c976092a5066e821bcebd7c51c2a543))

## [0.10.14](https://github.com/home-operations/kopiur/compare/0.10.13...0.10.14) (2026-10-13)


### Features

* **controller:** browse credential projection ([#574](https://github.com/home-operations/kopiur/issues/574)) ([036b287](https://github.com/home-operations/kopiur/commit/036b28710cba34eb0ec37b6d0066c2487b94a56a))
* **npm:** update web ui dependencies ([#576](https://github.com/home-operations/kopiur/issues/576)) ([f8f8c79](https://github.com/home-operations/kopiur/commit/f8f8c796d2301295d838f90ff303b19ee3414642))
* **npm:** update web ui dependencies ([#580](https://github.com/home-operations/kopiur/issues/580)) ([0941888](https://github.com/home-operations/kopiur/commit/09418884ec5f9e7b49af825ede87423f9572e154))
* **rust:** update crate insta (1.48.0 → 1.49.0) ([#577](https://github.com/home-operations/kopiur/issues/577)) ([ae79e0e](https://github.com/home-operations/kopiur/commit/ae79e0ed85ac9d067321599f743272a1db69f0db))


### Bug Fixes

* **deps:** replace unmaintained serde_yaml with serde-saphyr ([#581](https://github.com/home-operations/kopiur/issues/581)) ([a632172](https://github.com/home-operations/kopiur/commit/a632172e1cd26edc748f5ca0e8d65a711726b62c))
* **ui:** read Envoy Gateway's base64 groups header, and grant roles from values ([#573](https://github.com/home-operations/kopiur/issues/573)) ([d7ccd1e](https://github.com/home-operations/kopiur/commit/d7ccd1e65299c3a02953731feccf6a668eec67b6))


### Continuous Integration

* **renovate:** regenerate generated files on Renovate pull requests ([#578](https://github.com/home-operations/kopiur/issues/578)) ([a3803ca](https://github.com/home-operations/kopiur/commit/a3803cada1533310bb8c112db2ac1c306cdc0064))


### Miscellaneous Chores

* **mise:** update mise tools ([#565](https://github.com/home-operations/kopiur/issues/565)) ([ce24476](https://github.com/home-operations/kopiur/commit/ce24476a42605b5070c7d68ee6493def1f0fa4ef))
* **mise:** update mise tools ([#575](https://github.com/home-operations/kopiur/issues/575)) ([0688267](https://github.com/home-operations/kopiur/commit/0688267e6c2f950469c81b3aa7aa8c7ef6fbb446))
* **mise:** update tool oxfmt (0.71.0 → 0.72.0) ([#566](https://github.com/home-operations/kopiur/issues/566)) ([906af4f](https://github.com/home-operations/kopiur/commit/906af4fce75f4500146680064e173df30beebf8d))

## [0.10.13](https://github.com/home-operations/kopiur/compare/0.10.12...0.10.13) (2026-10-11)


### Features

* **npm:** update dependency lucide-react (1.48.0 → 1.49.0) ([#541](https://github.com/home-operations/kopiur/issues/541)) ([ce00cdb](https://github.com/home-operations/kopiur/commit/ce00cdb3ba9c8bae9f75b133cd9576f5e0196954))
* **npm:** update web ui dependencies ([#533](https://github.com/home-operations/kopiur/issues/533)) ([1fd11d0](https://github.com/home-operations/kopiur/commit/1fd11d06899c4953d748137528a34834408ef01d))
* **npm:** update web ui dependencies ([#553](https://github.com/home-operations/kopiur/issues/553)) ([a9fbd8f](https://github.com/home-operations/kopiur/commit/a9fbd8f01c3ab4c414d1070622da2a10c5e1c0cd))
* **npm:** update web ui dependencies ([#564](https://github.com/home-operations/kopiur/issues/564)) ([c00d81e](https://github.com/home-operations/kopiur/commit/c00d81e797262550f9f791357d4b43a04364a59e))
* **ui:** claude design system and complete UI redesign ([#560](https://github.com/home-operations/kopiur/issues/560)) ([4d54344](https://github.com/home-operations/kopiur/commit/4d54344367f6799ee015c3cb150286f62628f2fe))


### Bug Fixes

* **mise:** restore generated lock sidecars ([0b53f48](https://github.com/home-operations/kopiur/commit/0b53f48bea3532e5e05270f00aa8aca6350b142f))
* **npm:** update dependency typescript-eslint (8.71.0 → 8.71.1) ([#554](https://github.com/home-operations/kopiur/issues/554)) ([c3da280](https://github.com/home-operations/kopiur/commit/c3da2809941b0ce0c9776534954d4151848978dd))
* **rust:** update crate libc (0.2.189 → 0.2.190) ([#555](https://github.com/home-operations/kopiur/issues/555)) ([9bedaf8](https://github.com/home-operations/kopiur/commit/9bedaf865a5c8185ff94a609f54c6bb29ca4aab2))
* **rust:** update crate tokio (1.53.1 → 1.53.2) ([#556](https://github.com/home-operations/kopiur/issues/556)) ([cc4b5f0](https://github.com/home-operations/kopiur/commit/cc4b5f0b3d8ce1a02641bf2ff423eb4f7827bffa))


### Continuous Integration

* **renovate:** remove the dispatch workflow ([cbd7d46](https://github.com/home-operations/kopiur/commit/cbd7d462f92bd22a97fca7633d5f2a7de6d9e2be))


### Miscellaneous Chores

* **github-action:** update action jdx/mise-action (v5.0.1 → v5.1.1) ([#557](https://github.com/home-operations/kopiur/issues/557)) ([8c5326c](https://github.com/home-operations/kopiur/commit/8c5326ce250de0da8e287442ae761c3286ac9454))
* **github-action:** update github-actions ([#549](https://github.com/home-operations/kopiur/issues/549)) ([1bea8ce](https://github.com/home-operations/kopiur/commit/1bea8ced1f3d196e2ba334f23e39db2f18067552))
* **github-action:** update github-actions ([#562](https://github.com/home-operations/kopiur/issues/562)) ([05a8ae5](https://github.com/home-operations/kopiur/commit/05a8ae5d41c729311e1d8d19445dffab25dfca0a))
* **github-release:** update release helm-unittest/helm-unittest (v1.2.0 → v1.2.1) ([#542](https://github.com/home-operations/kopiur/issues/542)) ([5aa81b8](https://github.com/home-operations/kopiur/commit/5aa81b89d3524b7b0f903777fa370d1326fb2e27))
* **mise:** update mise tools ([#538](https://github.com/home-operations/kopiur/issues/538)) ([128ba86](https://github.com/home-operations/kopiur/commit/128ba864593a2d9dcb4fe2aa643a0bc40309df10))
* **mise:** update mise tools ([#550](https://github.com/home-operations/kopiur/issues/550)) ([379efb7](https://github.com/home-operations/kopiur/commit/379efb7d551c1d444be606eb2b5f31008163c76f))
* **mise:** update tool aqua:astral-sh/uv (0.12.20 → 0.12.21) ([#540](https://github.com/home-operations/kopiur/issues/540)) ([6ce9ec4](https://github.com/home-operations/kopiur/commit/6ce9ec40d416c38d5f14e30584bda384bc64aa6b))
* **mise:** update tool lefthook (2.1.16 → 2.1.17) ([#551](https://github.com/home-operations/kopiur/issues/551)) ([6ced90b](https://github.com/home-operations/kopiur/commit/6ced90b0f169d4ff9953dd0608b5b3c5800d73f5))
* **mise:** update tool oxfmt (0.70.0 → 0.71.0) ([#531](https://github.com/home-operations/kopiur/issues/531)) ([0d391aa](https://github.com/home-operations/kopiur/commit/0d391aa8cb3339ccdb3200a8ce159ca3e2b02095))
* **mise:** upgrade lockfile to format revision 3 ([155374a](https://github.com/home-operations/kopiur/commit/155374a981b190a222a11392607e7ddde4401f2a))

## [0.10.12](https://github.com/home-operations/kopiur/compare/0.10.11...0.10.12) (2026-10-02)


### Features

* **npm:** update dependency pnpm (12.6.0 → 12.7.0) ([#523](https://github.com/home-operations/kopiur/issues/523)) ([dcc498c](https://github.com/home-operations/kopiur/commit/dcc498c8a10d0613326b563ccb35fc811faa222d))


### Continuous Integration

* compile once and share the build across every test and image job ([#530](https://github.com/home-operations/kopiur/issues/530)) ([e066fca](https://github.com/home-operations/kopiur/commit/e066fca1f9095f613cfa00f1312b709c4de20c3e))


### Miscellaneous Chores

* **deps:** lock file maintenance (pep621) ([#525](https://github.com/home-operations/kopiur/issues/525)) ([937201c](https://github.com/home-operations/kopiur/commit/937201cd59688f4494b971c56b57355e1aaffc67))
* **github-action:** update action jdx/mise-action (v4.3.0 → v5.0.0) ([#537](https://github.com/home-operations/kopiur/issues/537)) ([48d6987](https://github.com/home-operations/kopiur/commit/48d698756771c9acecf24806b45c88f2ce6e13c7))
* **github-release:** update release helm-unittest/helm-unittest (v1.1.2 → v1.2.0) ([#536](https://github.com/home-operations/kopiur/issues/536)) ([8eda630](https://github.com/home-operations/kopiur/commit/8eda630f1af697efea4fca881e013b5bd04fa214))
* **mise:** lock file maintenance tool (mise) ([#526](https://github.com/home-operations/kopiur/issues/526)) ([2a05816](https://github.com/home-operations/kopiur/commit/2a058167f950a1730c10ca7b5e9429bb50563e15))
* **mise:** update mise tools ([#532](https://github.com/home-operations/kopiur/issues/532)) ([2795874](https://github.com/home-operations/kopiur/commit/279587423f376682c6d7fee8b490e21d40779f21))
* **mise:** update tool pnpm (12.6.0 → 12.7.0) ([#522](https://github.com/home-operations/kopiur/issues/522)) ([ac7a759](https://github.com/home-operations/kopiur/commit/ac7a7596bd642016a697b9ce1d1bb33bacda58e6))
* **npm:** lock file maintenance dependency (npm) ([#527](https://github.com/home-operations/kopiur/issues/527)) ([10629e6](https://github.com/home-operations/kopiur/commit/10629e6c3ca52812de027ebb8e3ba3e652125c05))
* **rust:** lock file maintenance crate (cargo) ([#528](https://github.com/home-operations/kopiur/issues/528)) ([53f019c](https://github.com/home-operations/kopiur/commit/53f019ce734ac8ee1e1baf04943af41a8683e41c))
* **rust:** lock file maintenance crate (cargo) ([#529](https://github.com/home-operations/kopiur/issues/529)) ([f28d47d](https://github.com/home-operations/kopiur/commit/f28d47d3b4b6ba0bf860ca7391b624921ac8b890))

## [0.10.11](https://github.com/home-operations/kopiur/compare/0.10.10...0.10.11) (2026-09-28)


### Features

* **npm:** update dependency @tanstack/react-query (5.102.8 → 5.104.0) ([#495](https://github.com/home-operations/kopiur/issues/495)) ([256d1e7](https://github.com/home-operations/kopiur/commit/256d1e7a66f1da337beccda564952ef368abf3f2))
* **npm:** update dependency @types/node (26.5.0 → 26.6.3) ([#496](https://github.com/home-operations/kopiur/issues/496)) ([3a2a56a](https://github.com/home-operations/kopiur/commit/3a2a56aaf6b6d40bfa35fcbf75f44951fce74e74))
* **npm:** update dependency lucide-react (1.42.0 → 1.48.0) ([#498](https://github.com/home-operations/kopiur/issues/498)) ([311b37b](https://github.com/home-operations/kopiur/commit/311b37b6bce1ee295d02c12c7f769c20f0296639))
* **npm:** update dependency pnpm (12.3.4 → 12.6.0) ([#499](https://github.com/home-operations/kopiur/issues/499)) ([797faf6](https://github.com/home-operations/kopiur/commit/797faf6c8849d5ef6594cd24cef00ef5c972fb0d))
* **npm:** update dependency typescript (5.9.3 → 6.0.3) ([#517](https://github.com/home-operations/kopiur/issues/517)) ([57ceea2](https://github.com/home-operations/kopiur/commit/57ceea287ee4b8f406276f1292ffe6ff66a278c2))
* **npm:** update dependency typescript-eslint (8.70.1 → 8.71.0) ([#510](https://github.com/home-operations/kopiur/issues/510)) ([1521541](https://github.com/home-operations/kopiur/commit/152154134cfa2263cdb5721c0f49bef9af1350fa))
* **npm:** update eslint monorepo (major) ([#519](https://github.com/home-operations/kopiur/issues/519)) ([52c8bee](https://github.com/home-operations/kopiur/commit/52c8bee1046c16ef0481f761336c5174a647ed64))
* **npm:** update react monorepo (19.2.18 → 19.3.0) ([#500](https://github.com/home-operations/kopiur/issues/500)) ([315870b](https://github.com/home-operations/kopiur/commit/315870b50334ecc96e9b5193d832f86c036a1e1f))
* **npm:** update web UI dependencies ([#511](https://github.com/home-operations/kopiur/issues/511)) ([a8c284a](https://github.com/home-operations/kopiur/commit/a8c284a827ed6843ba107b92c5fa89866f477f7c))
* **rust:** update crate constant_time_eq (0.4.2 → 0.6.0) ([#501](https://github.com/home-operations/kopiur/issues/501)) ([b041681](https://github.com/home-operations/kopiur/commit/b0416818e6396da85a12861e5713a6d150e6075c))
* **rust:** update crate tower-http (0.6.11 → 0.7.1) ([#502](https://github.com/home-operations/kopiur/issues/502)) ([2e07799](https://github.com/home-operations/kopiur/commit/2e0779900d2e5aea2fc9befc7a7dd79ecfc5e304))
* **rust:** update opentelemetry to 0.33 and tracing-opentelemetry to 0.34 ([#520](https://github.com/home-operations/kopiur/issues/520)) ([4885bf8](https://github.com/home-operations/kopiur/commit/4885bf876c15eb47a176e62386bdb63a6d404463))
* **ui:** a web console for Kopiur ([#460](https://github.com/home-operations/kopiur/issues/460)) ([e616b77](https://github.com/home-operations/kopiur/commit/e616b77ad75b44fad06d81626a17b7c8f82e2e85))


### Bug Fixes

* **catalog:** expire stale discovered Snapshots past the 1,000-entry window ([#476](https://github.com/home-operations/kopiur/issues/476)) ([#486](https://github.com/home-operations/kopiur/issues/486)) ([4e90a5e](https://github.com/home-operations/kopiur/commit/4e90a5e41bc7ee38584dd89fb858b6ccbec257a4))
* make user-facing messages plain and short ([#490](https://github.com/home-operations/kopiur/issues/490)) ([8b3fb1b](https://github.com/home-operations/kopiur/commit/8b3fb1b789b4f15d27bbd1af1a8ed00f720f4232))
* **npm:** update dependency eslint-plugin-react-refresh (0.5.6 → 0.5.7) ([#491](https://github.com/home-operations/kopiur/issues/491)) ([45f3803](https://github.com/home-operations/kopiur/commit/45f3803fe762ecb0551429d9bd91bc710d2c78d7))
* **npm:** update dependency typescript-eslint (8.70.0 → 8.70.1) ([#492](https://github.com/home-operations/kopiur/issues/492)) ([667a4b3](https://github.com/home-operations/kopiur/commit/667a4b34cf3a7feb0029e6f99efa76f25641f7ea))


### Continuous Integration

* **e2e:** skip shards for SPA-only changes and cap matrix parallelism ([#509](https://github.com/home-operations/kopiur/issues/509)) ([f9a591e](https://github.com/home-operations/kopiur/commit/f9a591e40f8dc0244cb3ed9d24e229c05d063bc2))


### Miscellaneous Chores

* **github-action:** update action ubuntu (24.04 → 26.04) ([#469](https://github.com/home-operations/kopiur/issues/469)) ([b52506e](https://github.com/home-operations/kopiur/commit/b52506e955bf284574894ae4536b1eb5c6da056a))
* **mise:** update mise tools ([#508](https://github.com/home-operations/kopiur/issues/508)) ([07f3aea](https://github.com/home-operations/kopiur/commit/07f3aeac65f11aad88c86b1172fd37e9fdca4fb5))
* **mise:** update tool aqua:astral-sh/uv (0.12.17 → 0.12.18) ([#487](https://github.com/home-operations/kopiur/issues/487)) ([31f8d1f](https://github.com/home-operations/kopiur/commit/31f8d1f0114450953d1fda753c93c95b39014e91))
* **mise:** update tool kubectl (1.37.0 → 1.37.1) ([#489](https://github.com/home-operations/kopiur/issues/489)) ([093c2d4](https://github.com/home-operations/kopiur/commit/093c2d4a32c3c85933d67c052e78194b05ccaf4c))
* **mise:** update tool oxfmt (0.68.0 → 0.70.0) ([#484](https://github.com/home-operations/kopiur/issues/484)) ([9cf7e98](https://github.com/home-operations/kopiur/commit/9cf7e9875b66e68c83c00626dd066c199353ea56))
* **mise:** update tool pnpm (12.3.4 → 12.6.0) ([#494](https://github.com/home-operations/kopiur/issues/494)) ([de0aed5](https://github.com/home-operations/kopiur/commit/de0aed5ade9107c761f3321b4b91a9ab2bf07fca))
* **renovate:** drop the npm release-age rule now in the shared preset ([#516](https://github.com/home-operations/kopiur/issues/516)) ([7b33080](https://github.com/home-operations/kopiur/commit/7b3308071e24a42e47c5e3fbc92a9faa9f9ca035))
* **renovate:** group web UI updates and record the SPA's version pins ([#515](https://github.com/home-operations/kopiur/issues/515)) ([70cbea0](https://github.com/home-operations/kopiur/commit/70cbea0f3bcc5df41e526bb87814ef466dc855a0))
* **renovate:** hold npm updates for pnpm's minimumReleaseAge ([#513](https://github.com/home-operations/kopiur/issues/513)) ([0d42d06](https://github.com/home-operations/kopiur/commit/0d42d06acd02e4afc0da3fe3c1bbe1716c5b63b2))
* **renovate:** lift the eslint 9 pin ([#518](https://github.com/home-operations/kopiur/issues/518)) ([b16334a](https://github.com/home-operations/kopiur/commit/b16334aa2d5ae18d201974b7f6b550be6fc05a53))

## [0.10.10](https://github.com/home-operations/kopiur/compare/0.10.9...0.10.10) (2026-09-25)


### Bug Fixes

* batch snapshot deletes and checkpoint-poisoned replication ([#477](https://github.com/home-operations/kopiur/issues/477)) ([#481](https://github.com/home-operations/kopiur/issues/481)) ([183337c](https://github.com/home-operations/kopiur/commit/183337cb1a6e574a59b3b024ee484fe911975d5c))
* **container:** update image busybox (cac8f90 → fd7dc98) ([#479](https://github.com/home-operations/kopiur/issues/479)) ([945a106](https://github.com/home-operations/kopiur/commit/945a106a6571f6d7490c70baacb4116a47f3579c))
* **container:** update image busybox (dc2d74b → cac8f90) ([#478](https://github.com/home-operations/kopiur/issues/478)) ([8531656](https://github.com/home-operations/kopiur/commit/85316560199f7580fc7ff90aa746c51ef8bb53f3))
* **e2e:** move MinIO/mc to the pgsty fork; preload digest refs via crictl ([#485](https://github.com/home-operations/kopiur/issues/485)) ([a4f0233](https://github.com/home-operations/kopiur/commit/a4f0233d308284fb9cacbe85e6017642c57e1127))
* **rust:** update crate clap (4.6.6 → 4.6.7) ([#465](https://github.com/home-operations/kopiur/issues/465)) ([fcddd45](https://github.com/home-operations/kopiur/commit/fcddd45a9e504c5ad906b46688fafc96024eadc3))
* **rust:** update crate rand (0.10.2 → 0.10.3) ([#473](https://github.com/home-operations/kopiur/issues/473)) ([026c0f4](https://github.com/home-operations/kopiur/commit/026c0f4f41cf83b7eba01ed5e91cb87933bba2b3))
* **rust:** update crate thiserror (2.0.20 → 2.0.21) ([#482](https://github.com/home-operations/kopiur/issues/482)) ([1457622](https://github.com/home-operations/kopiur/commit/1457622d822d296bcf36f463c2df50830277ce8f))


### Continuous Integration

* **github-action:** update github-actions ([#468](https://github.com/home-operations/kopiur/issues/468)) ([af27b2e](https://github.com/home-operations/kopiur/commit/af27b2efd26af79155ecbe6561eff669739c46ef))


### Miscellaneous Chores

* **github-action:** update action codecov/codecov-action (v7.1.0 → v7.1.1) ([#472](https://github.com/home-operations/kopiur/issues/472)) ([5a3f76b](https://github.com/home-operations/kopiur/commit/5a3f76b7621bf297d8dbb409a47f3981d519f618))
* **mise:** update mise tools ([#463](https://github.com/home-operations/kopiur/issues/463)) ([69698aa](https://github.com/home-operations/kopiur/commit/69698aacc146ae9f364cec3c9928599673fe0e5b))
* **mise:** update tool aqua:astral-sh/uv (0.12.15 → 0.12.16) ([#474](https://github.com/home-operations/kopiur/issues/474)) ([8a45270](https://github.com/home-operations/kopiur/commit/8a45270d1ab8cc690fd52b7d15c60427f1e6875e))
* **mise:** update tool aqua:astral-sh/uv (0.12.16 → 0.12.17) ([#475](https://github.com/home-operations/kopiur/issues/475)) ([b94926b](https://github.com/home-operations/kopiur/commit/b94926b302a8f0402334c900ba320cb26d46fbc6))
* **mise:** update tool node (24.20.0 → v24.21.0) ([#457](https://github.com/home-operations/kopiur/issues/457)) ([fc67c05](https://github.com/home-operations/kopiur/commit/fc67c05180a069b2e5b040ad257959c241b3fa40))
* **mise:** update tool oxfmt (0.66.0 → 0.68.0) ([#459](https://github.com/home-operations/kopiur/issues/459)) ([0614d12](https://github.com/home-operations/kopiur/commit/0614d12d1f2063e0ceea040aff4c3f19642d60fb))
* **mise:** update tool rust (1.98.0 → 1.98.1) ([#447](https://github.com/home-operations/kopiur/issues/447)) ([3b2d33e](https://github.com/home-operations/kopiur/commit/3b2d33e2ba92339ea621ad90a92a57881798d7ca))
* **renovate:** inherit the automerge rules from the shared preset ([#483](https://github.com/home-operations/kopiur/issues/483)) ([5b9feb6](https://github.com/home-operations/kopiur/commit/5b9feb645bde890ef3ac1302ba0eacef72a226ec))

## [0.10.9](https://github.com/home-operations/kopiur/compare/0.10.8...0.10.9) (2026-09-19)


### Bug Fixes

* **rust:** update crate reqwest (0.13.4 → 0.13.5) ([#453](https://github.com/home-operations/kopiur/issues/453)) ([fadb44d](https://github.com/home-operations/kopiur/commit/fadb44d6dd036a2fe899d00ddce4fca8cb68ad98))
* streamed command sources, epoch parameters, per-PVC verification, per-run mover overrides ([#436](https://github.com/home-operations/kopiur/issues/436) [#451](https://github.com/home-operations/kopiur/issues/451) [#456](https://github.com/home-operations/kopiur/issues/456) [#458](https://github.com/home-operations/kopiur/issues/458) [#461](https://github.com/home-operations/kopiur/issues/461) [#464](https://github.com/home-operations/kopiur/issues/464)) ([#467](https://github.com/home-operations/kopiur/issues/467)) ([0e4bf7b](https://github.com/home-operations/kopiur/commit/0e4bf7b4427c61880c5498a41b5f22b99d4734a9))


### Miscellaneous Chores

* **mise:** update tool aqua:taiki-e/cargo-llvm-cov (0.9.0 → 0.9.1) ([#455](https://github.com/home-operations/kopiur/issues/455)) ([882faef](https://github.com/home-operations/kopiur/commit/882faeffa1f599319645f375be6b39d0b69a17e8))

## [0.10.8](https://github.com/home-operations/kopiur/compare/0.10.7...0.10.8) (2026-09-08)


### Bug Fixes

* **container:** update image busybox (9532d8c → dc2d74b) ([#439](https://github.com/home-operations/kopiur/issues/439)) ([0bad734](https://github.com/home-operations/kopiur/commit/0bad734b080c9948f9488f02f85bb41edd23020c))
* re-initialize ack for wiped repositories ([#435](https://github.com/home-operations/kopiur/issues/435)), populator fan-out with per-PVC source paths ([#443](https://github.com/home-operations/kopiur/issues/443)), helm README ([#436](https://github.com/home-operations/kopiur/issues/436)) ([#449](https://github.com/home-operations/kopiur/issues/449)) ([fdfa9a6](https://github.com/home-operations/kopiur/commit/fdfa9a64f47053f51606779b1e9e225997b85a41))
* **rust:** update crate rustls (0.23.43 → 0.23.44) ([#448](https://github.com/home-operations/kopiur/issues/448)) ([b9e10a6](https://github.com/home-operations/kopiur/commit/b9e10a6c9a5a188979eee863bd7ef0c7c8d99d0c))


### Miscellaneous Chores

* **github-action:** update action actions/deploy-pages (v5.0.0 → v5.0.1) ([#444](https://github.com/home-operations/kopiur/issues/444)) ([f601ebd](https://github.com/home-operations/kopiur/commit/f601ebdbfdd72030c5a926a397f6e056fd510a42))
* **github-action:** update action helm/kind-action (v1.14.0 → v1.15.0) ([#446](https://github.com/home-operations/kopiur/issues/446)) ([94ab9de](https://github.com/home-operations/kopiur/commit/94ab9de1bd4bcc32795db0c110cfd54ab82a42d9))
* **mise:** update mise tools ([#399](https://github.com/home-operations/kopiur/issues/399)) ([ffae98a](https://github.com/home-operations/kopiur/commit/ffae98a2582cf4320c5499b7f4d8c74410bc98c5))
* **mise:** update tool aqua:astral-sh/uv (0.12.7 → 0.12.8) ([#442](https://github.com/home-operations/kopiur/issues/442)) ([8954063](https://github.com/home-operations/kopiur/commit/89540637659e2ea226ec6947290bab7a47eab8ef))
* **mise:** update tool aqua:astral-sh/uv (0.12.8 → 0.12.9) ([#445](https://github.com/home-operations/kopiur/issues/445)) ([5a88ac6](https://github.com/home-operations/kopiur/commit/5a88ac617576649fce2994d98391b94035410fda))
* **mise:** update tool aqua:astral-sh/uv (0.12.9 → 0.12.10) ([#450](https://github.com/home-operations/kopiur/issues/450)) ([c32246a](https://github.com/home-operations/kopiur/commit/c32246a09314a5c4e8a5a254a7f2394d8a04e94e))
* **mise:** update tool zizmor (1.29.0 → 1.30.0) ([#441](https://github.com/home-operations/kopiur/issues/441)) ([908a427](https://github.com/home-operations/kopiur/commit/908a427aa3296270f66c12eafd5224c889a9cbd1))

## [0.10.7](https://github.com/home-operations/kopiur/compare/0.10.6...0.10.7) (2026-09-02)


### Features

* per-repository mover-Job concurrency limits + jitter hardening ([#437](https://github.com/home-operations/kopiur/issues/437)) ([1529aa9](https://github.com/home-operations/kopiur/commit/1529aa91973b055f113f59f816371f663d5cf1b2))

## [0.10.6](https://github.com/home-operations/kopiur/compare/0.10.5...0.10.6) (2026-09-01)


### Features

* **errors:** clarify user-facing Kubernetes error/warning messages ([#431](https://github.com/home-operations/kopiur/issues/431)) ([099d0a1](https://github.com/home-operations/kopiur/commit/099d0a1a47642352ed9b75a6fb2d327312d8db00))


### Bug Fixes

* **controller:** remove the NoAdoptableHistory warning event ([#429](https://github.com/home-operations/kopiur/issues/429)) ([a3dccb4](https://github.com/home-operations/kopiur/commit/a3dccb46cadd97aa774fdfa4338d3a60182b018b))
* kopia UI server never received the backend auth Secret — split-secret creds, per-secret mirrors, server identity ([#416](https://github.com/home-operations/kopiur/issues/416)) ([#424](https://github.com/home-operations/kopiur/issues/424)) ([ab1327a](https://github.com/home-operations/kopiur/commit/ab1327a59442306173540e228d155068e3926218))
* **rust:** update crate rcgen (0.14.9 → 0.14.10) ([#423](https://github.com/home-operations/kopiur/issues/423)) ([48c10a3](https://github.com/home-operations/kopiur/commit/48c10a369026e9dcc07186a367009133f35d3869))


### Miscellaneous Chores

* **github-action:** update action anchore/sbom-action (v0.24.0 → v0.24.1) ([#427](https://github.com/home-operations/kopiur/issues/427)) ([4aee76d](https://github.com/home-operations/kopiur/commit/4aee76d53e228aed40fe4dcf7a162cd5eb90d151))
* **github-action:** update action anchore/sbom-action (v0.24.1 → v0.24.2) ([#432](https://github.com/home-operations/kopiur/issues/432)) ([0d029d4](https://github.com/home-operations/kopiur/commit/0d029d4dd63ddb3599000f693ae3cdfc0415ffd1))
* **mise:** update tool aqua:astral-sh/uv (0.12.5 → 0.12.6) ([#422](https://github.com/home-operations/kopiur/issues/422)) ([d06d57c](https://github.com/home-operations/kopiur/commit/d06d57c18567350e1a7912846ab8a621bd5e5497))
* **mise:** update tool aqua:astral-sh/uv (0.12.6 → 0.12.7) ([#428](https://github.com/home-operations/kopiur/issues/428)) ([36f8f56](https://github.com/home-operations/kopiur/commit/36f8f5690fb1b86d8886d02c5853f32ac0b0df61))
* **mise:** update tool aqua:dadav/helm-schema (0.23.4 → 0.23.5) ([#412](https://github.com/home-operations/kopiur/issues/412)) ([c1ad2a1](https://github.com/home-operations/kopiur/commit/c1ad2a13ddd920a6a1998addee6c2fc8b12ee2e9))
* **mise:** update tool kubectl (1.36.4 → 1.37.0) ([#426](https://github.com/home-operations/kopiur/issues/426)) ([08eb492](https://github.com/home-operations/kopiur/commit/08eb49285776da09dcdf20c3a598f4d51e30d8d3))
* **mise:** update tool lefthook (2.1.11 → 2.1.12) ([#430](https://github.com/home-operations/kopiur/issues/430)) ([21312e5](https://github.com/home-operations/kopiur/commit/21312e500caf45db462b40aad5685f39a02d55e1))
* **mise:** update tool node (24.19.0 → v24.20.0) ([#425](https://github.com/home-operations/kopiur/issues/425)) ([9e4ffb8](https://github.com/home-operations/kopiur/commit/9e4ffb8db77510e41c2a7c9defbcc6753ac26163))

## [0.10.5](https://github.com/home-operations/kopiur/compare/0.10.4...0.10.5) (2026-08-28)


### Bug Fixes

* deadline-killed bootstrap classification, maintenance gate exemption, relaunch backoff + self-healing escalation ([#417](https://github.com/home-operations/kopiur/issues/417)) ([ff8b396](https://github.com/home-operations/kopiur/commit/ff8b396e15e8d365a702b506cd615e681b045815))
* manualRun explicit-null completedAt, tri-state Restore gate, throttle honored in every mover flow ([#394](https://github.com/home-operations/kopiur/issues/394), [#393](https://github.com/home-operations/kopiur/issues/393), [#374](https://github.com/home-operations/kopiur/issues/374)) ([#411](https://github.com/home-operations/kopiur/issues/411)) ([8f0399f](https://github.com/home-operations/kopiur/commit/8f0399fd48f68bdc0f77f53d2e9d590daf92fe01))


### Miscellaneous Chores

* **github-action:** update action jdx/mise-action (v4.2.5 → v4.3.0) ([#419](https://github.com/home-operations/kopiur/issues/419)) ([6234791](https://github.com/home-operations/kopiur/commit/6234791035ebde151c43b7128373867d220dcd90))

## [0.10.4](https://github.com/home-operations/kopiur/compare/0.10.3...0.10.4) (2026-08-24)


### Bug Fixes

* **chart:** give flowSchema its doc comment and timings a clean schema entry ([#397](https://github.com/home-operations/kopiur/issues/397)) ([7c8dd3f](https://github.com/home-operations/kopiur/commit/7c8dd3ffb68f7373a7e72bbbe3ea36bfb6b5f939))
* **mover:** read status.resolved via the /status subresource ([#408](https://github.com/home-operations/kopiur/issues/408)) ([06fc2f9](https://github.com/home-operations/kopiur/commit/06fc2f93a3133b891fefb729b65304b323646613))


### Miscellaneous Chores

* **github-action:** update action docker/github-builder (v1.16.0 → v1.17.0) ([#407](https://github.com/home-operations/kopiur/issues/407)) ([b6d7d04](https://github.com/home-operations/kopiur/commit/b6d7d04ed37b58f8c91354dc1537c3943cc85330))
* **mise:** update mise tools ([#400](https://github.com/home-operations/kopiur/issues/400)) ([b1a83f8](https://github.com/home-operations/kopiur/commit/b1a83f8f8b381b815a70fe419acdfeaa5df96a90))
* **mise:** update tool kubectl (1.36.3 → 1.36.4) ([#405](https://github.com/home-operations/kopiur/issues/405)) ([274e3d6](https://github.com/home-operations/kopiur/commit/274e3d67cb62bcb467452592bfb9ce02033bad14))
* **mise:** update tool lefthook (2.1.10 → 2.1.11) ([#406](https://github.com/home-operations/kopiur/issues/406)) ([2ba700d](https://github.com/home-operations/kopiur/commit/2ba700dfa96abfb3b9e613bb126e83819208c0a6))
* **mise:** update tool rust (1.97.1 → 1.98.0) ([#403](https://github.com/home-operations/kopiur/issues/403)) ([c655005](https://github.com/home-operations/kopiur/commit/c6550054916a6818b506026ec2a4165ba63a0e33))
* **mise:** update tool yq (4.53.3 → 4.53.4) ([#402](https://github.com/home-operations/kopiur/issues/402)) ([d1ed8a7](https://github.com/home-operations/kopiur/commit/d1ed8a7ded8b432793f81b94b740cb4ff94eb094))
* **mise:** update tool yq (4.53.4 → 4.53.6) ([#404](https://github.com/home-operations/kopiur/issues/404)) ([dd5878c](https://github.com/home-operations/kopiur/commit/dd5878cfb1f324635ec97ecec3fbb8f2e9f360b6))

## [0.10.3](https://github.com/home-operations/kopiur/compare/0.10.2...0.10.3) (2026-08-18)


### Features

* **repository:** seed a fresh repository from its replica — DR for replicated repositories ([#380](https://github.com/home-operations/kopiur/issues/380)) ([#396](https://github.com/home-operations/kopiur/issues/396)) ([74665dc](https://github.com/home-operations/kopiur/commit/74665dc7ae245523b3b21e907ca6663e4d172e47))


### Bug Fixes

* **rust:** update crate cel (0.14.2 → 0.14.3) ([#387](https://github.com/home-operations/kopiur/issues/387)) ([bf9aa0c](https://github.com/home-operations/kopiur/commit/bf9aa0c90544e2acea7bed056d0e49f2635b5a6c))
* **rust:** update crate http-body-util (0.1.4 → 0.1.5) ([#381](https://github.com/home-operations/kopiur/issues/381)) ([6354e17](https://github.com/home-operations/kopiur/commit/6354e177736bbbe1b8b482828ce5c95cb0040b3a))


### Miscellaneous Chores

* **github-action:** update action jdx/mise-action (v4.2.4 → v4.2.5) ([#388](https://github.com/home-operations/kopiur/issues/388)) ([1040c9e](https://github.com/home-operations/kopiur/commit/1040c9ea0918a86107ce764fbfbc3b742d8a8b15))
* **mise:** update tool aqua:astral-sh/uv (0.12.3 → 0.12.4) ([#390](https://github.com/home-operations/kopiur/issues/390)) ([bf3916c](https://github.com/home-operations/kopiur/commit/bf3916cfdef9e7555c8cad063820b42818549d53))
* **mise:** update tool aqua:astral-sh/uv (0.12.4 → 0.12.5) ([#395](https://github.com/home-operations/kopiur/issues/395)) ([b919878](https://github.com/home-operations/kopiur/commit/b9198789ede21d5f7a2b0566ac3ee9eef54cb66f))
* **mise:** update tool helm (4.2.3 → 4.2.4) ([#389](https://github.com/home-operations/kopiur/issues/389)) ([5b134fa](https://github.com/home-operations/kopiur/commit/5b134faaeff2ebefd0b98513344daebd960dcf5a))
* **mise:** Update tool oxfmt (0.62.0 → 0.63.0) ([#386](https://github.com/home-operations/kopiur/issues/386)) ([65db237](https://github.com/home-operations/kopiur/commit/65db2378b4c23de220a407673f71504b3a6d87a0))

## [0.10.2](https://github.com/home-operations/kopiur/compare/0.10.1...0.10.2) (2026-08-13)


### Performance Improvements

* **controller:** store-backed reads, LIST dedup, bounded PVC retries, client-side request metrics ([#382](https://github.com/home-operations/kopiur/issues/382)) ([#383](https://github.com/home-operations/kopiur/issues/383)) ([2b07022](https://github.com/home-operations/kopiur/commit/2b07022b0d8bd531634371dc949611e01c8cb049))

## [0.10.1](https://github.com/home-operations/kopiur/compare/0.10.0...0.10.1) (2026-08-11)


### Bug Fixes

* **mise:** something about mise warnings ([#373](https://github.com/home-operations/kopiur/issues/373)) ([fde8073](https://github.com/home-operations/kopiur/commit/fde8073235387b7b54931a33e22a43dd684b7e06))
* **rust:** update crate cel (0.14.1 → 0.14.2) ([#379](https://github.com/home-operations/kopiur/issues/379)) ([4a60221](https://github.com/home-operations/kopiur/commit/4a60221b49bc2ab984b1cb6076b923b4be985387))
* **rust:** update crate futures (0.3.33 → 0.3.34) ([#378](https://github.com/home-operations/kopiur/issues/378)) ([ff657b8](https://github.com/home-operations/kopiur/commit/ff657b8083b41bebe731ce093aa5b4e43bdd410f))
* **rust:** update crate rcgen (0.14.8 → 0.14.9) ([#377](https://github.com/home-operations/kopiur/issues/377)) ([e3b3b3f](https://github.com/home-operations/kopiur/commit/e3b3b3f767f0f6130ab7ec69bdb75f22abc77ec7))


### Miscellaneous Chores

* **mise:** Update tool aqua:astral-sh/uv (0.12.2 → 0.12.3) ([#375](https://github.com/home-operations/kopiur/issues/375)) ([952af6d](https://github.com/home-operations/kopiur/commit/952af6d8aa5bb5bcb0587ef3ea8a5a9789a9aefa))

## [0.10.0](https://github.com/home-operations/kopiur/compare/0.9.5...0.10.0) (2026-08-09)


### ⚠ BREAKING CHANGES

* **rust:** Update crate base64 (0.22.1 → 0.23.1) ([#366](https://github.com/home-operations/kopiur/issues/366))

### Features

* **rust:** Update crate base64 (0.22.1 → 0.23.1) ([#366](https://github.com/home-operations/kopiur/issues/366)) ([2c6e3e7](https://github.com/home-operations/kopiur/commit/2c6e3e7cb53706fd20d1096342292f583930e671))
* SnapshotReplication (logical snapshot-level replication) + SnapshotPolicy multi-repository fan-out ([#370](https://github.com/home-operations/kopiur/issues/370)) ([4e06e42](https://github.com/home-operations/kopiur/commit/4e06e42f2f9eb8711c17c443d0e51deead45c55d))


### Continuous Integration

* **github-action:** Update action Swatinem/rust-cache (v2.9.1 → v2.9.2) ([#372](https://github.com/home-operations/kopiur/issues/372)) ([e4ce173](https://github.com/home-operations/kopiur/commit/e4ce173b44b37fd0f5bfb5fbc98892d67ccff63f))


### Miscellaneous Chores

* **mise:** Update mise tools ([#367](https://github.com/home-operations/kopiur/issues/367)) ([d6f82f4](https://github.com/home-operations/kopiur/commit/d6f82f488883a0fecb7b41888d216ae8cfe4b3a4))
* **mise:** Update tool cosign (3.1.2 → 3.1.3) ([#371](https://github.com/home-operations/kopiur/issues/371)) ([558b9f4](https://github.com/home-operations/kopiur/commit/558b9f4d487e93e75d7d42ffa59d3e68eea8ed48))

## [0.9.5](https://github.com/home-operations/kopiur/compare/0.9.4...0.9.5) (2026-08-08)


### Bug Fixes

* deliver s3 tls.caBundleRef to every kopia invocation ([#365](https://github.com/home-operations/kopiur/issues/365)) ([cda0237](https://github.com/home-operations/kopiur/commit/cda0237d3ed9d6b980c79125c521ece5a618b79f))
* doctor misses structurally-blocked work ([#359](https://github.com/home-operations/kopiur/issues/359)) + phase/gate exhaustiveness ratchet ([#363](https://github.com/home-operations/kopiur/issues/363)) ([b844974](https://github.com/home-operations/kopiur/commit/b844974fd2f4d899a54315bef990d96146607d91))
* **rust:** update crate thiserror (2.0.19 → 2.0.20) ([#360](https://github.com/home-operations/kopiur/issues/360)) ([4aa646d](https://github.com/home-operations/kopiur/commit/4aa646d9578c1406593769a6ae2db33894e15a22))


### Continuous Integration

* **github-action:** Update action docker/github-builder (v1.15.0 → v1.16.0) ([#362](https://github.com/home-operations/kopiur/issues/362)) ([db32818](https://github.com/home-operations/kopiur/commit/db32818586c75de393c7285fd0204be5ddfa8c5e))

## [0.9.4](https://github.com/home-operations/kopiur/compare/0.9.3...0.9.4) (2026-08-08)


### Features

* **docs:** Update README.md ([#358](https://github.com/home-operations/kopiur/issues/358)) ([05d2506](https://github.com/home-operations/kopiur/commit/05d2506fb7e5a81d4db22abdb68cf78037150e70))


### Bug Fixes

* implement pvcSelector/groupBy ([#346](https://github.com/home-operations/kopiur/issues/346)) and model deduped backups as Unchanged ([#351](https://github.com/home-operations/kopiur/issues/351)) ([#354](https://github.com/home-operations/kopiur/issues/354)) ([a2b9ae6](https://github.com/home-operations/kopiur/commit/a2b9ae6ee5e6de729108a2f7b88894a027b61d95))
* **rust:** update crate clap (4.6.5 → 4.6.6) ([#357](https://github.com/home-operations/kopiur/issues/357)) ([e9ca396](https://github.com/home-operations/kopiur/commit/e9ca3969fdc746b6b1f96f72e7668fab2c2117be))


### Miscellaneous Chores

* **mise:** Update tool node (24.18.1 → v24.19.0) ([#353](https://github.com/home-operations/kopiur/issues/353)) ([2f28c6d](https://github.com/home-operations/kopiur/commit/2f28c6d8daa4f90eb4fc213c0ababdf3b65730ce))
* **mise:** Update tool oxfmt (0.61.0 → 0.62.0) ([#356](https://github.com/home-operations/kopiur/issues/356)) ([e95df6b](https://github.com/home-operations/kopiur/commit/e95df6bade7327bc8ad238e3466e030a08de8082))

## [0.9.3](https://github.com/home-operations/kopiur/compare/0.9.2...0.9.3) (2026-08-05)


### Features

* repository-level circuit breaker — stop fanning out doomed Jobs when the backend is unreachable ([#350](https://github.com/home-operations/kopiur/issues/350)) ([5d787b9](https://github.com/home-operations/kopiur/commit/5d787b98eb606ed8410f57db26cfc1004cd35ce9))


### Bug Fixes

* **rust:** update crate base64 (0.23.0 → 0.23.1) ([#349](https://github.com/home-operations/kopiur/issues/349)) ([11e7aa8](https://github.com/home-operations/kopiur/commit/11e7aa83b324418102537e0f7355aafff4063abb))


### Continuous Integration

* **github-action:** Update action jdx/mise-action (v4.2.3 → v4.2.4) ([#347](https://github.com/home-operations/kopiur/issues/347)) ([1c9cf3b](https://github.com/home-operations/kopiur/commit/1c9cf3b5b31690792bd0e0ff645c2607c7dfaec2))


### Miscellaneous Chores

* **renovate:** keep 0.x minors out of automerge ([#352](https://github.com/home-operations/kopiur/issues/352)) ([95d672a](https://github.com/home-operations/kopiur/commit/95d672af7d97a0b1b539610c208a316316b77e0a))

## [0.9.2](https://github.com/home-operations/kopiur/compare/0.9.1...0.9.2) (2026-08-02)


### Features

* **repository:** object-lock blob retention ([#332](https://github.com/home-operations/kopiur/issues/332)); fix blank volumeSnapshotClassName ([#344](https://github.com/home-operations/kopiur/issues/344)) ([dab8fdd](https://github.com/home-operations/kopiur/commit/dab8fdd84ca35514640a6c76eb473689d9a0c6b8))


### Bug Fixes

* **ci:** fail the merge gate on cancelled jobs, and cut e2e artifact time ([#330](https://github.com/home-operations/kopiur/issues/330)) ([1847a8a](https://github.com/home-operations/kopiur/commit/1847a8a61e050e44af6a574b10555a2b2df96cda))
* **rust:** update crate time (0.3.54 → 0.3.55) ([#337](https://github.com/home-operations/kopiur/issues/337)) ([ee1b951](https://github.com/home-operations/kopiur/commit/ee1b951c12799f9b09f32ad0e26b8a707ca3fb48))


### Continuous Integration

* **github-action:** Update action docker/github-builder (v1.14.0 → v1.15.0) ([#327](https://github.com/home-operations/kopiur/issues/327)) ([f5514fc](https://github.com/home-operations/kopiur/commit/f5514fcb93b70a71e1a495d69fbcc4585e5cb7f6))
* **github-action:** Update action docker/login-action (v4.5.1 → v4.5.2) ([#331](https://github.com/home-operations/kopiur/issues/331)) ([d90efdf](https://github.com/home-operations/kopiur/commit/d90efdfcefee8afe55ebcb7292952db4cdb995f0))
* **github-action:** Update action docker/login-action (v4.5.2 → v4.6.0) ([#339](https://github.com/home-operations/kopiur/issues/339)) ([b783bcc](https://github.com/home-operations/kopiur/commit/b783bcc175d05ce225156aa36fedbf0c20a90db3))
* **github-action:** Update action home-operations/.github/actions/workflow-lint (v1.0.2 → v1.0.3) ([#343](https://github.com/home-operations/kopiur/issues/343)) ([4af16d5](https://github.com/home-operations/kopiur/commit/4af16d5b3863fb97537840a74db14e504f960ec1))
* update shared actions and use self-repository syntax ([#341](https://github.com/home-operations/kopiur/issues/341)) ([559e23f](https://github.com/home-operations/kopiur/commit/559e23f02e26895ed4f0d58346c9d19123824f42))


### Miscellaneous Chores

* **deps:** lock file maintenance (pep621) ([#334](https://github.com/home-operations/kopiur/issues/334)) ([e19ae0e](https://github.com/home-operations/kopiur/commit/e19ae0e65728496caa378e846fc7168b0c6a3198))
* **mise:** Lock file maintenance tool (mise) ([#335](https://github.com/home-operations/kopiur/issues/335)) ([666afb5](https://github.com/home-operations/kopiur/commit/666afb5af1abe1f42b9f006c2c953bf67a5f5060))
* **mise:** prune lockfile to used platforms ([#342](https://github.com/home-operations/kopiur/issues/342)) ([741d6a4](https://github.com/home-operations/kopiur/commit/741d6a4bf6dd7aba99f4b46178c4faf3643d4698))
* **mise:** Update tool aqua:astral-sh/uv (0.12.0 → 0.12.1) ([#333](https://github.com/home-operations/kopiur/issues/333)) ([3ed2766](https://github.com/home-operations/kopiur/commit/3ed276634bac7609b7a2e04146912cbfff10942e))
* **mise:** Update tool promtool (3.13.1 → 3.13.2) ([#329](https://github.com/home-operations/kopiur/issues/329)) ([ac1752e](https://github.com/home-operations/kopiur/commit/ac1752e296328fd41b178f76905930fd0b6b9258))
* **mise:** Update tool zizmor (1.28.0 → 1.29.0) ([#340](https://github.com/home-operations/kopiur/issues/340)) ([410dc26](https://github.com/home-operations/kopiur/commit/410dc2671ddd46000cb17057460ca15f7c55ddce))
* **release-please:** standardize the release pull request title pattern ([#338](https://github.com/home-operations/kopiur/issues/338)) ([21013a3](https://github.com/home-operations/kopiur/commit/21013a318c7ef16f0685798c12d6357e671a8ff2))
* **rust:** lock file maintenance crate (cargo) ([#336](https://github.com/home-operations/kopiur/issues/336)) ([8606177](https://github.com/home-operations/kopiur/commit/8606177aa55ed4e46a87e238410f306120e60b92))

## [0.9.1](https://github.com/home-operations/kopiur/compare/0.9.0...0.9.1) (2026-07-29)


### Features

* **rust:** update crate http (1.4.2 → 1.5.0) ([#323](https://github.com/home-operations/kopiur/issues/323)) ([cf0b149](https://github.com/home-operations/kopiur/commit/cf0b14938c6d0f34e7c0dfd0e7520a6c5f1d0fbf))


### Bug Fixes

* **controller:** survive a slow API server instead of abdicating on the first one ([#319](https://github.com/home-operations/kopiur/issues/319)) ([#324](https://github.com/home-operations/kopiur/issues/324)) ([df7e90c](https://github.com/home-operations/kopiur/commit/df7e90cbef115f95e6d3ea5cef9d2de1d118d8f6))
* **rust:** update crate rustls (0.23.42 → 0.23.43) ([#326](https://github.com/home-operations/kopiur/issues/326)) ([2f5123e](https://github.com/home-operations/kopiur/commit/2f5123ee7576e5d07a23373d0d47f2161342b95b))


### Tests

* **e2e:** retry flaky tests with cargo-nextest ([#322](https://github.com/home-operations/kopiur/issues/322)) ([558ac85](https://github.com/home-operations/kopiur/commit/558ac85d837148381c19bdbae1ff1cb1c4470156))


### Miscellaneous Chores

* **mise:** Update tool aqua:astral-sh/uv (0.11.33 → 0.12.0) ([#320](https://github.com/home-operations/kopiur/issues/320)) ([66ec350](https://github.com/home-operations/kopiur/commit/66ec350e349a54c4d8c7abaf9cb5a3844e18566c))
* **mise:** Update tool node (24.18.0 → v24.18.1) ([#325](https://github.com/home-operations/kopiur/issues/325)) ([1c833a4](https://github.com/home-operations/kopiur/commit/1c833a4e5eed2816445b102b5e1003a0d470357e))

## [0.9.0](https://github.com/home-operations/kopiur/compare/0.8.1...0.9.0) (2026-07-28)


### ⚠ BREAKING CHANGES

* **rust:** Update crate serial_test (3.5.0 → 4.0.1) ([#307](https://github.com/home-operations/kopiur/issues/307))
* **secctx:** identity-aware mover merge, recorded snapshot identity, restore inherit-from-snapshot ([#304](https://github.com/home-operations/kopiur/issues/304))

### Features

* **rust:** Update crate serial_test (3.5.0 → 4.0.1) ([#307](https://github.com/home-operations/kopiur/issues/307)) ([4392e4a](https://github.com/home-operations/kopiur/commit/4392e4a8e286df589f4f5ba12149fa8d4ce1e2de))
* **secctx:** identity-aware mover merge, recorded snapshot identity, restore inherit-from-snapshot ([#304](https://github.com/home-operations/kopiur/issues/304)) ([0632a29](https://github.com/home-operations/kopiur/commit/0632a2914e90e703a67f912167551f81ae873b07))


### Bug Fixes

* **rust:** update crate cel (0.14.0 → 0.14.1) ([#317](https://github.com/home-operations/kopiur/issues/317)) ([00cf539](https://github.com/home-operations/kopiur/commit/00cf539af433b11b1d0cf395bd5294feb6a9f5e8))
* **rust:** update crate schemars (1.2.1 → 1.2.2) ([#313](https://github.com/home-operations/kopiur/issues/313)) ([b6e6268](https://github.com/home-operations/kopiur/commit/b6e62688ff7ebac47bbce0cd04b123173115217d))


### Build System

* **mise:** add actionlint and refresh the lockfile ([#309](https://github.com/home-operations/kopiur/issues/309)) ([e74c9b3](https://github.com/home-operations/kopiur/commit/e74c9b37891f51ad8c1b47bf9ae993d0f657bf0d))


### Continuous Integration

* adopt the shared workflow-lint and docs-build actions ([#310](https://github.com/home-operations/kopiur/issues/310)) ([7d4b329](https://github.com/home-operations/kopiur/commit/7d4b3297341c16ec2a7d0c6b57e3db1c40363842))
* gate pull requests on Build Success and share the docs build ([#306](https://github.com/home-operations/kopiur/issues/306)) ([1b693aa](https://github.com/home-operations/kopiur/commit/1b693aa6670e771b3676a509c106f74215e5f3f4))
* **github-action:** Update action docker/login-action (v4.5.0 → v4.5.1) ([#312](https://github.com/home-operations/kopiur/issues/312)) ([29d00b1](https://github.com/home-operations/kopiur/commit/29d00b1a3a02b84efbcc2b2f5723544e24e84ce5))
* **github-action:** Update action jdx/mise-action (v4.2.1 → v4.2.2) ([#311](https://github.com/home-operations/kopiur/issues/311)) ([65bbca4](https://github.com/home-operations/kopiur/commit/65bbca419d6d01471efcd231a4b55ecb7713eaae))
* **github-action:** Update action jdx/mise-action (v4.2.2 → v4.2.3) ([#315](https://github.com/home-operations/kopiur/issues/315)) ([5f517d4](https://github.com/home-operations/kopiur/commit/5f517d4184df71486684695b82c8b205058a638a))
* skip release-please PRs in checks and drop nightly e2e ([#305](https://github.com/home-operations/kopiur/issues/305)) ([ee6d4f5](https://github.com/home-operations/kopiur/commit/ee6d4f57b935e1c9d160cb3161878047fd490146))


### Miscellaneous Chores

* **krew:** kopiur 0.8.1 manifest ([84df757](https://github.com/home-operations/kopiur/commit/84df7575c9c0c139f0199b530236052b082b422e))
* **mise:** Update tool aqua:astral-sh/uv (0.11.32 → 0.11.33) ([#318](https://github.com/home-operations/kopiur/issues/318)) ([f63bc3a](https://github.com/home-operations/kopiur/commit/f63bc3a33ad1ee96876889e5078648922cc0bd3f))
* **mise:** Update tool oxfmt (0.60.0 → 0.61.0) ([#314](https://github.com/home-operations/kopiur/issues/314)) ([bdbf6c6](https://github.com/home-operations/kopiur/commit/bdbf6c6bb50cfca0dc18f3e074422e108ebc6c9f))
* **renovate:** drop the stale automerge overrides ([#308](https://github.com/home-operations/kopiur/issues/308)) ([c13a3d5](https://github.com/home-operations/kopiur/commit/c13a3d5d4d0aa507de2c2b24769b83029d1b9ca2))
* standardize release-please changelog sections ([#316](https://github.com/home-operations/kopiur/issues/316)) ([273d0f8](https://github.com/home-operations/kopiur/commit/273d0f833b52b04652bc7fd4bc10844d4a5c4881))

## [0.8.1](https://github.com/home-operations/kopiur/compare/0.8.0...0.8.1) (2026-07-24)


### Features

* **deps:** update rust crate base64 (0.22.1 → 0.23.0) ([#293](https://github.com/home-operations/kopiur/issues/293)) ([5ab14d5](https://github.com/home-operations/kopiur/commit/5ab14d5e7d19af218c0273c70ce3d42ac05064da))
* **deps:** update rust crate kube (4.0.0 → 4.2.0) ([#288](https://github.com/home-operations/kopiur/issues/288)) ([b067458](https://github.com/home-operations/kopiur/commit/b0674583347dd4b017b15256c8a6a5a778f7db5a))
* httpRequest hook headers ([#290](https://github.com/home-operations/kopiur/issues/290)) + recovery-aware alerts ([#280](https://github.com/home-operations/kopiur/issues/280)) ([#296](https://github.com/home-operations/kopiur/issues/296)) ([f388a14](https://github.com/home-operations/kopiur/commit/f388a14f6a0310fdd2d18ebd4e5f3d85ce84948b))
* **renovate:** automerge if it passes CI ([66f243f](https://github.com/home-operations/kopiur/commit/66f243f3e763504b567d78489488c32d4253e5bc))


### Bug Fixes

* **controller:** survive an API-server outage without exhausting file descriptors ([#287](https://github.com/home-operations/kopiur/issues/287)) ([ce184b6](https://github.com/home-operations/kopiur/commit/ce184b6835fcc02926dfb373993ee122311811ca))
* **deps:** update rust crate clap (4.6.2 → 4.6.3) ([#277](https://github.com/home-operations/kopiur/issues/277)) ([e3d4113](https://github.com/home-operations/kopiur/commit/e3d4113034ce1a327c688ecc316dd7b6fd15fbe2))
* **deps:** update rust crate libc (0.2.186 → 0.2.189) ([#283](https://github.com/home-operations/kopiur/issues/283)) ([2b2e636](https://github.com/home-operations/kopiur/commit/2b2e6363aa99496ba3233d400a97b4a93473a13b))
* **deps:** update rust crate serde_json (1.0.150 → 1.0.151) ([#275](https://github.com/home-operations/kopiur/issues/275)) ([1410f42](https://github.com/home-operations/kopiur/commit/1410f42f97e94d96ad11ded78bc71591b97043e3))
* **deps:** update rust crate time (0.3.53 → 0.3.54) ([#276](https://github.com/home-operations/kopiur/issues/276)) ([ff250ff](https://github.com/home-operations/kopiur/commit/ff250ffdacf7f276d7ecd67fc0d958c1ddddc9d4))
* **deps:** update rust crate tokio (1.53.0 → 1.53.1) ([#281](https://github.com/home-operations/kopiur/issues/281)) ([82082e9](https://github.com/home-operations/kopiur/commit/82082e9323a81c241df9cb003e7db5dbc22bb71e))
* **helm:** stamp Chart.yaml version on release + document image sub-fields ([#289](https://github.com/home-operations/kopiur/issues/289)) ([041549a](https://github.com/home-operations/kopiur/commit/041549a338642855a132cd720fa86bfbb78f992e))
* **probe:** stamp the health probe at launch so it stops recycling its Job ([#273](https://github.com/home-operations/kopiur/issues/273)) ([#278](https://github.com/home-operations/kopiur/issues/278)) ([7fa3657](https://github.com/home-operations/kopiur/commit/7fa36571698908691e24c6abe65a4b1bb705476c))
* **release:** use the generic updater for Chart.yaml + stamp README badges ([#292](https://github.com/home-operations/kopiur/issues/292)) ([f4a3141](https://github.com/home-operations/kopiur/commit/f4a31419b40bd1eba3b56496ef50671e2ca24a43))
* retention-aware adoption stops the adopt/prune/rediscover livelock ([#299](https://github.com/home-operations/kopiur/issues/299)) ([4093f12](https://github.com/home-operations/kopiur/commit/4093f12185b2156c7a50bfeff114e0a6588ecb7d))


### Styles

* indent markdown at 2 to match embedded yaml ([#279](https://github.com/home-operations/kopiur/issues/279)) ([06885e0](https://github.com/home-operations/kopiur/commit/06885e069a0bec4b88ea7de09d3945a7e6652dc0))


### Miscellaneous Chores

* **github-release:** Update release helm-unittest/helm-unittest (v1.1.1 → v1.1.2) ([#301](https://github.com/home-operations/kopiur/issues/301)) ([e62272d](https://github.com/home-operations/kopiur/commit/e62272d7b0567a4e987fd27d5965648abb0d50ab))
* **krew:** kopiur 0.8.0 manifest ([2be416f](https://github.com/home-operations/kopiur/commit/2be416ffd31c367d502ede66fb9a9eaea1465df6))
* **mise:** Update tool aqua:astral-sh/uv (0.11.29 → 0.11.30) ([#282](https://github.com/home-operations/kopiur/issues/282)) ([e12f96c](https://github.com/home-operations/kopiur/commit/e12f96c1e7a798e173b28563facd2adc60f0ba70))
* **mise:** Update tool aqua:astral-sh/uv (0.11.30 → 0.11.31) ([#286](https://github.com/home-operations/kopiur/issues/286)) ([a3f31e6](https://github.com/home-operations/kopiur/commit/a3f31e68a03d98ce90d9eccd9811636ba920e8a0))
* **mise:** Update tool aqua:astral-sh/uv (0.11.31 → 0.11.32) ([#298](https://github.com/home-operations/kopiur/issues/298)) ([9d8c171](https://github.com/home-operations/kopiur/commit/9d8c171a199d52cf256c72c2d85e046111354d32))
* **mise:** Update tool kubectl (1.36.2 → 1.36.3) ([#291](https://github.com/home-operations/kopiur/issues/291)) ([ef290f8](https://github.com/home-operations/kopiur/commit/ef290f81aac128ba54f8a3f10ff4c8b3e0f00dc3))
* **mise:** Update tool oxfmt (0.59.0 → 0.60.0) ([#284](https://github.com/home-operations/kopiur/issues/284)) ([ad8a18a](https://github.com/home-operations/kopiur/commit/ad8a18a15548f0e7dbe5b0dacd1fc69dfad59744))
* **mise:** Update tool rust (1.96.1 → 1.97.1) ([#222](https://github.com/home-operations/kopiur/issues/222)) ([fbeb2fa](https://github.com/home-operations/kopiur/commit/fbeb2faa68d4e7a8790c5a00582a3f1fb1496f78))
* **mise:** Update tool zizmor (1.27.0 → 1.28.0) ([#285](https://github.com/home-operations/kopiur/issues/285)) ([9ef35ce](https://github.com/home-operations/kopiur/commit/9ef35ce8c9605e4be0c26b83a8cea6a71c34cd67))

## [0.8.0](https://github.com/home-operations/kopiur/compare/0.7.5...0.8.0) (2026-07-19)

### ⚠ BREAKING CHANGES

- SnapshotPolicy deletion cascade + auto-adoption of discovered snapshots ([#272](https://github.com/home-operations/kopiur/issues/272))

### Features

- **deps:** update rust crate tokio (1.52.4 → 1.53.0) ([#264](https://github.com/home-operations/kopiur/issues/264)) ([6cab0c6](https://github.com/home-operations/kopiur/commit/6cab0c6d5ce56a1bae48a2b593ca7e57983dcec8))
- mass-deletion protection (cascade guard, per-repo breaker, batched deletes) ([#265](https://github.com/home-operations/kopiur/issues/265)) ([038ea6d](https://github.com/home-operations/kopiur/commit/038ea6d5685b2e8959b29314456332a40e7f5b64))
- SnapshotPolicy deletion cascade + auto-adoption of discovered snapshots ([#272](https://github.com/home-operations/kopiur/issues/272)) ([9da8c26](https://github.com/home-operations/kopiur/commit/9da8c2649f5ac5553de89121ae4e76e75d151880))

### Bug Fixes

- **deps:** update rust crate anyhow (1.0.103 → 1.0.104) ([#269](https://github.com/home-operations/kopiur/issues/269)) ([4d81496](https://github.com/home-operations/kopiur/commit/4d8149640ee59ec1676208920af4b257f5bea090))
- **deps:** update rust crate clap (4.6.1 → 4.6.2) ([#257](https://github.com/home-operations/kopiur/issues/257)) ([c238df1](https://github.com/home-operations/kopiur/commit/c238df13d1ac93158804875d9a1d98717395b382))
- **deps:** update rust crate futures (0.3.32 → 0.3.33) ([#268](https://github.com/home-operations/kopiur/issues/268)) ([926b52d](https://github.com/home-operations/kopiur/commit/926b52d3421ed39db8485252d3b6cea1bd8c0244))
- **deps:** update rust crate serde (1.0.228 → 1.0.229) ([#270](https://github.com/home-operations/kopiur/issues/270)) ([5fbd713](https://github.com/home-operations/kopiur/commit/5fbd71341c2fdd6a53bd6e3d8da4fbf1150a3caa))
- **deps:** update rust crate thiserror (2.0.18 → 2.0.19) ([#271](https://github.com/home-operations/kopiur/issues/271)) ([d83730f](https://github.com/home-operations/kopiur/commit/d83730f55aa805713cc50e60e77fbef1ae0be256))
- **deps:** update rust crate tokio (1.52.3 → 1.52.4) ([#261](https://github.com/home-operations/kopiur/issues/261)) ([accf6ae](https://github.com/home-operations/kopiur/commit/accf6ae98a37561ee1f4a8053acbe1f8d1d013db))
- writable backup source ([#254](https://github.com/home-operations/kopiur/issues/254)), stuck deletion finalizer ([#255](https://github.com/home-operations/kopiur/issues/255)), kopia epoch parameters ([#258](https://github.com/home-operations/kopiur/issues/258)) ([#263](https://github.com/home-operations/kopiur/issues/263)) ([94f9a15](https://github.com/home-operations/kopiur/commit/94f9a155ee2ffdbd5abd31b16393edd697faf6c4))

### Miscellaneous Chores

- **krew:** kopiur 0.7.5 manifest ([16d7390](https://github.com/home-operations/kopiur/commit/16d7390a5b188c647837c65ab7cd58ef2497de61))
- **mise:** Update tool aqua:astral-sh/uv (0.11.28 → 0.11.29) ([#256](https://github.com/home-operations/kopiur/issues/256)) ([f822335](https://github.com/home-operations/kopiur/commit/f822335ce16ed43e226a2868087a3592e726295d))
- **mise:** Update tool cosign (3.1.1 → 3.1.2) ([#267](https://github.com/home-operations/kopiur/issues/267)) ([649ba2e](https://github.com/home-operations/kopiur/commit/649ba2e59fe124f65c269f7e5cf6d4aebd452ac2))

## [0.7.5](https://github.com/home-operations/kopiur/compare/0.7.4...0.7.5) (2026-07-16)

### Bug Fixes

- **readme:** update readme admonition ([987957c](https://github.com/home-operations/kopiur/commit/987957c38b9ddfa1fe0ff75cdc3cac8d2d529181))
- **secctx:** SecurityContextCompatible is verified, not asserted; inherit merges with explicit ([#259](https://github.com/home-operations/kopiur/issues/259)) ([cbfd97d](https://github.com/home-operations/kopiur/commit/cbfd97dabb15c40807ef64c0ef4d51a3608da34e))

## [0.7.4](https://github.com/home-operations/kopiur/compare/0.7.3...0.7.4) (2026-07-15)

### Features

- bound Snapshot CR reconcile cost at scale ([#249](https://github.com/home-operations/kopiur/issues/249)) ([#253](https://github.com/home-operations/kopiur/issues/253)) ([3697aa9](https://github.com/home-operations/kopiur/commit/3697aa9ec618a40f32cae5d2f01a71ea050c0598))
- **docs:** clean up admonitions in docs ([71c5d85](https://github.com/home-operations/kopiur/commit/71c5d85068a8bfb468587275b12afc0f1c25db35))
- multi-cluster shared repository support — cluster identity, foreign-aware discovery, collision-free maintenance leases ([#251](https://github.com/home-operations/kopiur/issues/251)) ([a4593d8](https://github.com/home-operations/kopiur/commit/a4593d82049e6fd6a51903a788738c265bfe0f01))

### Bug Fixes

- batch of six open-issue fixes ([#248](https://github.com/home-operations/kopiur/issues/248) [#238](https://github.com/home-operations/kopiur/issues/238) [#245](https://github.com/home-operations/kopiur/issues/245) [#196](https://github.com/home-operations/kopiur/issues/196) [#237](https://github.com/home-operations/kopiur/issues/237) [#250](https://github.com/home-operations/kopiur/issues/250)) ([#252](https://github.com/home-operations/kopiur/issues/252)) ([045a5a5](https://github.com/home-operations/kopiur/commit/045a5a5038f4d5b2af28d4be5e15a004c6afde14))
- **deps:** update rust crate http-body-util (0.1.3 → 0.1.4) ([#244](https://github.com/home-operations/kopiur/issues/244)) ([4878006](https://github.com/home-operations/kopiur/commit/4878006e9750027792bef58e8ba22a0309a3bad4))
- **deps:** update rust crate rustls (0.23.41 → 0.23.42) ([#243](https://github.com/home-operations/kopiur/issues/243)) ([13b1dc4](https://github.com/home-operations/kopiur/commit/13b1dc4758a0401c54bcb2f577ff291af8c2620f))

### Miscellaneous Chores

- **krew:** kopiur 0.7.3 manifest ([d521675](https://github.com/home-operations/kopiur/commit/d5216755f2b1af9cf1e535fc929d4af9f63fee89))
- **mise:** Update tool aqua:EmbarkStudios/cargo-deny (0.19.9 → 0.20.2) ([#226](https://github.com/home-operations/kopiur/issues/226)) ([9c109b4](https://github.com/home-operations/kopiur/commit/9c109b4e4dc6be24b16249da17bdd1b38b62d8ad))
- **mise:** Update tool oxfmt (0.58.0 → 0.59.0) ([#246](https://github.com/home-operations/kopiur/issues/246)) ([41625e9](https://github.com/home-operations/kopiur/commit/41625e9487be3bf93d039559d5f5374c5af1e273))
- **mise:** Update tool zizmor (1.26.1 → 1.27.0) ([#247](https://github.com/home-operations/kopiur/issues/247)) ([fe10a6a](https://github.com/home-operations/kopiur/commit/fe10a6a74409a95adcff8c934698dcf4203ca234))

## [0.7.3](https://github.com/home-operations/kopiur/compare/0.7.2...0.7.3) (2026-07-12)

### Features

- add credential_projection to the cli ([#239](https://github.com/home-operations/kopiur/issues/239)) ([ffd551f](https://github.com/home-operations/kopiur/commit/ffd551f8da2349c3144abee68267f8ad685174c8))

### Bug Fixes

- bound projected credential Secrets to the mover Job, not the Snapshot CR ([#241](https://github.com/home-operations/kopiur/issues/241)) ([c035c2a](https://github.com/home-operations/kopiur/commit/c035c2a98885e3efcb920544c6e15893ae3d368d))
- populator no-op over bound PVCs, ClusterRepository secret namespace, stuck MaintenanceConfigured ([#236](https://github.com/home-operations/kopiur/issues/236)) ([b05c698](https://github.com/home-operations/kopiur/commit/b05c698dba8d2e876912bd2ac4d076a62e0e1ad2))

### Miscellaneous Chores

- **krew:** kopiur 0.7.2 manifest ([fd69b91](https://github.com/home-operations/kopiur/commit/fd69b91bec770477961d17de973ef9638d3943c0))

## [0.7.2](https://github.com/home-operations/kopiur/compare/0.7.1...0.7.2) (2026-07-11)

### Bug Fixes

- stable per-CR projected credential Secret names + legacy sweep ([#234](https://github.com/home-operations/kopiur/issues/234)) ([402945d](https://github.com/home-operations/kopiur/commit/402945dfd77e7b456c87eefa28e0c3ac48ea9b1e))

### Miscellaneous Chores

- **krew:** kopiur 0.7.1 manifest ([0d427d8](https://github.com/home-operations/kopiur/commit/0d427d8c6f769551e7538fac3d20ea08a16dac8f))

## [0.7.1](https://github.com/home-operations/kopiur/compare/0.7.0...0.7.1) (2026-07-10)

### Features

- expose kopia CLI tuning flags across the CRDs (closes [#216](https://github.com/home-operations/kopiur/issues/216)) ([#221](https://github.com/home-operations/kopiur/issues/221)) ([6c83418](https://github.com/home-operations/kopiur/commit/6c83418db7a4498cafe5c14d32b9b7761cf0ff41))
- staged-PVC storageClass/accessModes overrides + bind race fix (closes [#223](https://github.com/home-operations/kopiur/issues/223)) ([#228](https://github.com/home-operations/kopiur/issues/228)) ([416b68f](https://github.com/home-operations/kopiur/commit/416b68f55ea454b2646fb672a65854d0fd9d4d99))
- **tests:** also update e2e ([9a6a685](https://github.com/home-operations/kopiur/commit/9a6a685710f45a5132946b89e502abec0a10269a))

### Bug Fixes

- reap mover work-spec ConfigMaps at Job-terminal + orphan sweep ([#225](https://github.com/home-operations/kopiur/issues/225)) ([01c30a0](https://github.com/home-operations/kopiur/commit/01c30a04811ad98a9594bd07cd9393b6192bcc29))

### Miscellaneous Chores

- **krew:** kopiur 0.7.0 manifest ([3baf990](https://github.com/home-operations/kopiur/commit/3baf9908862d77fb4af2a7a170133071e9172241))
- **mise:** Update tool aqua:astral-sh/uv (0.11.27 → 0.11.28) ([#217](https://github.com/home-operations/kopiur/issues/217)) ([1d7d8b1](https://github.com/home-operations/kopiur/commit/1d7d8b1aeb34fd164ee33d9372a40d23e25909af))
- **mise:** Update tool helm (4.2.2 → 4.2.3) ([#227](https://github.com/home-operations/kopiur/issues/227)) ([b64f878](https://github.com/home-operations/kopiur/commit/b64f8788e8a885c9067590328a3dc011b79b7d6b))
- **mise:** Update tool lefthook (2.1.9 → 2.1.10) ([#218](https://github.com/home-operations/kopiur/issues/218)) ([7e3a79a](https://github.com/home-operations/kopiur/commit/7e3a79ac87780e07ef6c9cdc38155347bb5d6fd6))

## [0.7.0](https://github.com/home-operations/kopiur/compare/0.6.0...0.7.0) (2026-07-07)

### ⚠ BREAKING CHANGES

- **deps:** Update Rust crate croner (2.2.0 → 3.0.1) ([#45](https://github.com/home-operations/kopiur/issues/45))
- **controller:** inject replication destination credentials into the sync-to mover ([#200](https://github.com/home-operations/kopiur/issues/200)) (#207)
- **deps:** Update Rust crate kube (3.1.0 → 4.0.0) ([#124](https://github.com/home-operations/kopiur/issues/124))

### Features

- **deps:** update opentelemetry-rust monorepo (0.31.0 → 0.32.0) ([#169](https://github.com/home-operations/kopiur/issues/169)) ([355999f](https://github.com/home-operations/kopiur/commit/355999fd8379d9fde158b9a6376d38c958c5308e))
- **deps:** Update Rust crate croner (2.2.0 → 3.0.1) ([#45](https://github.com/home-operations/kopiur/issues/45)) ([0af8060](https://github.com/home-operations/kopiur/commit/0af806016a2b516695ea4cf7b30f3c885bbf8516))
- **deps:** Update Rust crate kube (3.1.0 → 4.0.0) ([#124](https://github.com/home-operations/kopiur/issues/124)) ([12d299c](https://github.com/home-operations/kopiur/commit/12d299cdb03c425c97cf66c57f950345cec08d52))
- **deps:** update rust crate rand (0.9.4 → 0.10.2) ([#102](https://github.com/home-operations/kopiur/issues/102)) ([b908d94](https://github.com/home-operations/kopiur/commit/b908d942a2c8e3f9aed18aee895dd85cb4585ce8))
- **deps:** update rust crate reqwest (0.12.28 → 0.13.4) ([#84](https://github.com/home-operations/kopiur/issues/84)) ([55cef3b](https://github.com/home-operations/kopiur/commit/55cef3bc3a41f28d7960819d473fd72ed3091fb4))

### Bug Fixes

- **controller:** inject replication destination credentials into the sync-to mover ([#200](https://github.com/home-operations/kopiur/issues/200)) ([#207](https://github.com/home-operations/kopiur/issues/207)) ([b787657](https://github.com/home-operations/kopiur/commit/b7876572e22a931d9f5119fef029702f4ad43423))
- **deps:** re-resolve Cargo.lock after concurrent dependency merges ([c8765f6](https://github.com/home-operations/kopiur/commit/c8765f6c8b252b55955363bb83661937452a7f48))

### Documentation

- credit GoReleaser Pro in the README ([#212](https://github.com/home-operations/kopiur/issues/212)) ([620bc88](https://github.com/home-operations/kopiur/commit/620bc88b0d7d67404ce168a7dbf649d7dd8e52f5))
- **upgrade:** add 0.5.x → 0.6.0 CRD migration guide ([#209](https://github.com/home-operations/kopiur/issues/209)) ([603eddb](https://github.com/home-operations/kopiur/commit/603eddbb91ec32eaf8bde9723daaf5097bd9cfff))
- **upgrade:** further clarify exactly how to upgrade from 0.5.x -&gt; 0.6.x ([cf4ea98](https://github.com/home-operations/kopiur/commit/cf4ea986f44f5c8d5a9428fea0ffe04414c356c4))
- **upgrade:** make the steps explicit, fix the CRD selector, cover Flux ([eac6fff](https://github.com/home-operations/kopiur/commit/eac6fff3fe914f92a1b315e6994661fefa9ddac0))

### Miscellaneous Chores

- **deps:** lock file maintenance ([#186](https://github.com/home-operations/kopiur/issues/186)) ([7290972](https://github.com/home-operations/kopiur/commit/7290972dd3f61ed6b8cc2b137abcac2374ee8467))
- **krew:** kopiur 0.6.0 manifest ([c3cd1ed](https://github.com/home-operations/kopiur/commit/c3cd1ed80c9f2c56041f8d4f56b54d6f8ffc7e5b))
- **mise:** Update tool aqua:astral-sh/uv (0.11.26 → 0.11.27) ([#211](https://github.com/home-operations/kopiur/issues/211)) ([da2ab78](https://github.com/home-operations/kopiur/commit/da2ab78962753c9e765e58c0a0c44dcb5b231346))
- **mise:** Update tool oxfmt (0.57.0 → 0.58.0) ([#213](https://github.com/home-operations/kopiur/issues/213)) ([93486ab](https://github.com/home-operations/kopiur/commit/93486ab88bd59efaecf66c25f0ea852725382003))
- **mise:** Update tool rust (1.95.0 → 1.96.1) ([#180](https://github.com/home-operations/kopiur/issues/180)) ([02b7aeb](https://github.com/home-operations/kopiur/commit/02b7aeb78aa26c2e0ffc0cc35477e77fe832d55c))

## [0.6.0](https://github.com/home-operations/kopiur/compare/0.5.2...0.6.0) (2026-07-06)

### ⚠ BREAKING CHANGES

- **chart:** regroup values to the org operator-chart shape ([#203](https://github.com/home-operations/kopiur/issues/203)) (#206)

### Features

- **chart:** regroup values to the org operator-chart shape ([#203](https://github.com/home-operations/kopiur/issues/203)) ([#206](https://github.com/home-operations/kopiur/issues/206)) ([abe07d6](https://github.com/home-operations/kopiur/commit/abe07d65df62de99835e3b0ef8b1bef114cb2532))
- **config:** clap flags with env fallback for controller, webhook and mover ([#204](https://github.com/home-operations/kopiur/issues/204)) ([7524f75](https://github.com/home-operations/kopiur/commit/7524f753f55131b218f5822397776ecf1c0aca9f))
- **docs:** generate the CRD field reference; emit hidden schema defaults; dual-stack binds; Helm env/probes ([#205](https://github.com/home-operations/kopiur/issues/205)) ([2de7030](https://github.com/home-operations/kopiur/commit/2de703084fcd41f87afc3ef05e5640bd7ca016a7))

### Miscellaneous Chores

- **krew:** kopiur 0.5.2 manifest ([6d2a155](https://github.com/home-operations/kopiur/commit/6d2a155ca6d068ecffcf843fadf8c10c3a760028))

## [0.5.2](https://github.com/home-operations/kopiur/compare/0.5.1...0.5.2) (2026-07-04)

### Features

- **docs:** update docs for some restores and tests ([a3e3850](https://github.com/home-operations/kopiur/commit/a3e38506d7c1b658b990e0206c2b38137ee8ca5e))

### Bug Fixes

- **controller:** transient VolumeSnapshot errors no longer terminally fail backups ([#201](https://github.com/home-operations/kopiur/issues/201)) ([757793f](https://github.com/home-operations/kopiur/commit/757793f9aefca6e669da1a44a6553af67e36af3d))

### Miscellaneous Chores

- **krew:** kopiur 0.5.1 manifest ([afb3ab2](https://github.com/home-operations/kopiur/commit/afb3ab2f8f9e118d140e75437e6b0f1c18a43b30))

## [0.5.1](https://github.com/home-operations/kopiur/compare/0.5.0...0.5.1) (2026-07-04)

### Features

- **cli:** release the kubectl plugin via goreleaser (Homebrew cask + krew) ([#187](https://github.com/home-operations/kopiur/issues/187)) ([6aa0080](https://github.com/home-operations/kopiur/commit/6aa008057677c32316efe19684789b0df43868f8))

### Miscellaneous Chores

- **krew:** kopiur 0.5.0 manifest ([1fab014](https://github.com/home-operations/kopiur/commit/1fab0143d1ff40d40c9411bdcca2cd2e03918ddf))

## [0.5.0](https://github.com/home-operations/kopiur/compare/0.4.13...0.5.0) (2026-07-04)

### ⚠ BREAKING CHANGES

- **api:** gate verification on a verifiable snapshot; nest quick under schedule ([#191](https://github.com/home-operations/kopiur/issues/191))
- **api:** copyMethod defaults to Snapshot; repo-level timezone defaults; KOPIUR_HTTP_ADDR ([#192](https://github.com/home-operations/kopiur/issues/192))
- **observability:** store-backed metrics — series live and die with their CRs ([#190](https://github.com/home-operations/kopiur/issues/190))

### Features

- **api:** copyMethod defaults to Snapshot; repo-level timezone defaults; KOPIUR_HTTP_ADDR ([#192](https://github.com/home-operations/kopiur/issues/192)) ([e1291d0](https://github.com/home-operations/kopiur/commit/e1291d057ca8872763d8f4c811f956dd613d4754))
- **api:** default files.ignoreRules to OS-artifact excludes (lost+found and friends) ([#193](https://github.com/home-operations/kopiur/issues/193)) ([0674b3b](https://github.com/home-operations/kopiur/commit/0674b3be797b5b7f45b1c09d6660f9ce6d809718))
- **api:** gate verification on a verifiable snapshot; nest quick under schedule ([#191](https://github.com/home-operations/kopiur/issues/191)) ([9bdc9a7](https://github.com/home-operations/kopiur/commit/9bdc9a70722bf70a5c4335fb11731128a19bc941))
- **deps:** update rust crate cel (0.13.0 → 0.14.0) ([#178](https://github.com/home-operations/kopiur/issues/178)) ([d98718c](https://github.com/home-operations/kopiur/commit/d98718c12d1c01827a99e367ca921f59a95daed5))

### Bug Fixes

- **deps:** update rust crate anyhow (1.0.102 → 1.0.103) ([#170](https://github.com/home-operations/kopiur/issues/170)) ([41257b8](https://github.com/home-operations/kopiur/commit/41257b89ce1857421918076493932a7bd3aeb587))
- **deps:** update rust crate rustls (0.23.40 → 0.23.41) ([#160](https://github.com/home-operations/kopiur/issues/160)) ([ebe8263](https://github.com/home-operations/kopiur/commit/ebe8263685cc30b6c020ed4110ec49bf90a6b36c))
- **deps:** update rust crate time (0.3.49 → 0.3.51) ([#157](https://github.com/home-operations/kopiur/issues/157)) ([393b58d](https://github.com/home-operations/kopiur/commit/393b58d50afb1a7489c004f0fc257bea61a59831))
- **observability:** store-backed metrics — series live and die with their CRs ([#190](https://github.com/home-operations/kopiur/issues/190)) ([576e457](https://github.com/home-operations/kopiur/commit/576e45773ed7e49673c0b26e49bff6029736ed78))

### Miscellaneous Chores

- **krew:** kopiur 0.4.13 manifest ([9c090a9](https://github.com/home-operations/kopiur/commit/9c090a996c227bee8dd108b7f99b57c6c3f9a933))
- **mise:** Update tool aqua:astral-sh/uv (0.11.21 → 0.11.24) ([#133](https://github.com/home-operations/kopiur/issues/133)) ([bacc9f8](https://github.com/home-operations/kopiur/commit/bacc9f856a60078f4caec62947e3068320a0c024))
- **mise:** Update tool aqua:astral-sh/uv (0.11.24 → 0.11.25) ([#173](https://github.com/home-operations/kopiur/issues/173)) ([183247e](https://github.com/home-operations/kopiur/commit/183247eb701d2a1c1cd6440548b309fc2e4a1125))
- **mise:** Update tool aqua:astral-sh/uv (0.11.25 → 0.11.26) ([#185](https://github.com/home-operations/kopiur/issues/185)) ([87c3bcb](https://github.com/home-operations/kopiur/commit/87c3bcb6cfd74de5e4300f83ff66e4905fdcada7))
- **mise:** Update tool node (22.22.3 → v24.18.0) ([#158](https://github.com/home-operations/kopiur/issues/158)) ([d0e0398](https://github.com/home-operations/kopiur/commit/d0e0398be49f1ec6f46ddc70fc56fad2c13aa9f9))
- **mise:** Update tool oxfmt (0.55.0 → 0.56.0) ([#161](https://github.com/home-operations/kopiur/issues/161)) ([e0c93c3](https://github.com/home-operations/kopiur/commit/e0c93c3f81ab50f43eb4a0b69a1a6698b103eb50))
- **mise:** Update tool oxfmt (0.56.0 → 0.57.0) ([#183](https://github.com/home-operations/kopiur/issues/183)) ([a1f0629](https://github.com/home-operations/kopiur/commit/a1f0629490d7b7d3f078ed5c78a85c69efaf4859))
- **renovate:** drop the dead cargo postUpgradeTask ([#177](https://github.com/home-operations/kopiur/issues/177)) ([83eba29](https://github.com/home-operations/kopiur/commit/83eba2949019ace1ecda459e64591f7b4baaac8b))
- **renovate:** inherit shared chart-docs postUpgradeTasks preset ([#179](https://github.com/home-operations/kopiur/issues/179)) ([2c614f9](https://github.com/home-operations/kopiur/commit/2c614f991d4ff3fc8bee6b1645eb6c64859ec8df))
- test out regenerating cargo lock on update ([55daa93](https://github.com/home-operations/kopiur/commit/55daa9385316cb86fb987d351626a0e03b20f323))

## [0.4.13](https://github.com/home-operations/kopiur/compare/0.4.12...0.4.13) (2026-06-24)

### Features

- native gdrive backend, rclone/bootstrap timeouts, CRD cleanups ([#152](https://github.com/home-operations/kopiur/issues/152), [#154](https://github.com/home-operations/kopiur/issues/154), [#155](https://github.com/home-operations/kopiur/issues/155)) ([#164](https://github.com/home-operations/kopiur/issues/164)) ([03b336c](https://github.com/home-operations/kopiur/commit/03b336c1b4714da629c222ba9dc403c980b4f102))
- **probe:** support repo health checks ([#165](https://github.com/home-operations/kopiur/issues/165)) ([d5b9eb2](https://github.com/home-operations/kopiur/commit/d5b9eb2eafa97e6cbed43bf2ac23777651e30acf))

### Bug Fixes

- **mise:** hopefully make the mise lock happy now ([d230ac7](https://github.com/home-operations/kopiur/commit/d230ac7e0bd59f6203aa6caa5d88f721f80a9728))
- **mover:** drop phase from the progress heartbeat (Restore "Running" 422) ([#163](https://github.com/home-operations/kopiur/issues/163)) ([84cdc6c](https://github.com/home-operations/kopiur/commit/84cdc6ce687ae52f731da2dde4de3a5a9500dc94))

### Miscellaneous Chores

- **krew:** kopiur 0.4.12 manifest ([2117b17](https://github.com/home-operations/kopiur/commit/2117b172613b8bcb2254198467df371a7c6fb1f0))

## [0.4.12](https://github.com/home-operations/kopiur/compare/0.4.11...0.4.12) (2026-06-22)

### Features

- **restore:** resolve "latest" for object-store backends in the mover Job ([#153](https://github.com/home-operations/kopiur/issues/153)) ([29fb2a4](https://github.com/home-operations/kopiur/commit/29fb2a4dc19c808f284dd5391da5fa19ef991718))

### Miscellaneous Chores

- **krew:** kopiur 0.4.11 manifest ([03c71d5](https://github.com/home-operations/kopiur/commit/03c71d516f84c490795502dff647cbf42d338330))
- **mise:** Update tool zizmor (1.25.2 → 1.26.1) ([#151](https://github.com/home-operations/kopiur/issues/151)) ([a3536c5](https://github.com/home-operations/kopiur/commit/a3536c54987c6330584560808ab3e7879a5023be))

## [0.4.11](https://github.com/home-operations/kopiur/compare/0.4.10...0.4.11) (2026-06-21)

### Features

- **dev:** oxfmt doesn't play nicely on fresh repo setup ([2907ed5](https://github.com/home-operations/kopiur/commit/2907ed50e65b04b7fd9522cfb0a9be131c59b187))
- repository health fail-fast, cron timezones, and verification successExpr fixes ([#150](https://github.com/home-operations/kopiur/issues/150)) ([9068373](https://github.com/home-operations/kopiur/commit/90683739162f491011fc3272dbf1b08981b31bcb))

### Miscellaneous Chores

- **krew:** kopiur 0.4.10 manifest ([5616213](https://github.com/home-operations/kopiur/commit/56162139235910bfc456d34f5139aea29a9214c0))

## [0.4.10](https://github.com/home-operations/kopiur/compare/0.4.9...0.4.10) (2026-06-20)

### Features

- **crds:** eh, validate some more schemas ([d59e6aa](https://github.com/home-operations/kopiur/commit/d59e6aa04dfe09b03a5a990704fac641b628c06a))
- **crds:** trim CRD descriptions to one sentence; move detail to docs ([#146](https://github.com/home-operations/kopiur/issues/146)) ([2ba82a6](https://github.com/home-operations/kopiur/commit/2ba82a6ed95e588cb1328da3ece27f054d7a2430))
- **crds:** try to slim up the CRDs some more ([990fff4](https://github.com/home-operations/kopiur/commit/990fff4c895ea2d32400b6c50e727f877add060e))
- **identity:** validate identity shape + guard re-identification on edit ([#141](https://github.com/home-operations/kopiur/issues/141)) ([2509680](https://github.com/home-operations/kopiur/commit/2509680ec5e1d305a947d8a5351402b629aecde7))
- **migrate:** offline/GitOps mode for `migrate volsync` ([#143](https://github.com/home-operations/kopiur/issues/143)) ([605df1f](https://github.com/home-operations/kopiur/commit/605df1f5a272bfcde2edb791b0cc0970c2fb5b0c))
- **scratch:** inherit deep-verify scratch defaults from moverDefaults.scratch ([#139](https://github.com/home-operations/kopiur/issues/139)) ([521f3b1](https://github.com/home-operations/kopiur/commit/521f3b13cc7435a6d04361d410a208dae4f2868b))

### Bug Fixes

- **restore:** provision empty volume on onMissingSnapshot=Continue ([#144](https://github.com/home-operations/kopiur/issues/144)) ([bc0d2ee](https://github.com/home-operations/kopiur/commit/bc0d2ee8492e4a7bf7bb4fafec916c1f9e38cf2b))
- **restore:** re-resolve kopia snapshot id after pin; heal stale ids ([#137](https://github.com/home-operations/kopiur/issues/137)) ([#142](https://github.com/home-operations/kopiur/issues/142)) ([c17dace](https://github.com/home-operations/kopiur/commit/c17dace26c0aac5ef5ea7aa7ff96cf5f1785cfd1))

### Miscellaneous Chores

- **krew:** kopiur 0.4.9 manifest ([399a346](https://github.com/home-operations/kopiur/commit/399a346572cd089b25ba4120720436cf37b7318f))

### Code Refactoring

- split oversized files into modules + extract kopiur-migrate crate ([#145](https://github.com/home-operations/kopiur/issues/145)) ([1ed484d](https://github.com/home-operations/kopiur/commit/1ed484daf3e0e0f8882f2787de161e59b0141c23))

## [0.4.9](https://github.com/home-operations/kopiur/compare/0.4.8...0.4.9) (2026-06-19)

### Features

- **docs:** add some more useful examples and documentation as well ([391598c](https://github.com/home-operations/kopiur/commit/391598c86b295c9ae3bce473b4f45f5063317749))
- **docs:** also update docs to remove ADR references ([90d80ae](https://github.com/home-operations/kopiur/commit/90d80ae6041c14572b707adb81ae978284783cb4))
- **docs:** update docs to avoid using `kubectl` everywhere ([a19d0d5](https://github.com/home-operations/kopiur/commit/a19d0d5bdcf47089b4138af1a5565552247a5f9c))
- **helm:** let's...not set CPU or MEM limits on resources for now ([5ae3608](https://github.com/home-operations/kopiur/commit/5ae3608e338623132eb4f034ec30aa13b933ed1e))
- move the controller monitoring port (metrics + health) to 8081 ([#130](https://github.com/home-operations/kopiur/issues/130)) ([6ef0b3f](https://github.com/home-operations/kopiur/commit/6ef0b3f708b26a0a0765ea43c0ff6242f2716166))
- **rbac:** update RBAC settings on the Helm Chart ([#131](https://github.com/home-operations/kopiur/issues/131)) ([0d5d0ee](https://github.com/home-operations/kopiur/commit/0d5d0ee58b2657dfbffc73729e058f50b52edcc8))
- **scratch:** mount an ephemeral pvc for use of the scratch dir ([#132](https://github.com/home-operations/kopiur/issues/132)) ([4e586a7](https://github.com/home-operations/kopiur/commit/4e586a78db3505137f06421f7e1fa9588300ab73))
- **secctx:** validate mover↔workload securityContext compatibility ([#134](https://github.com/home-operations/kopiur/issues/134)) ([6e76716](https://github.com/home-operations/kopiur/commit/6e767160e8bf283acb969a6ac1e94f0ada993323))

### Documentation

- **secctx:** reference + troubleshooting for the securityContext-compat feature ([#136](https://github.com/home-operations/kopiur/issues/136)) ([0ab8457](https://github.com/home-operations/kopiur/commit/0ab8457584c5bfac4d31a62afe5ecddfdad67851))

### Miscellaneous Chores

- **krew:** kopiur 0.4.8 manifest ([4ac97a0](https://github.com/home-operations/kopiur/commit/4ac97a088d743f5cd9c5f86a1acf037134c5f9eb))
- **mise:** update tool aqua:embarkstudios/cargo-deny (0.19.8 → 0.19.9) ([#118](https://github.com/home-operations/kopiur/issues/118)) ([ed66f18](https://github.com/home-operations/kopiur/commit/ed66f182637f15101b36c22c3b73ff992ba8e555))
- **mise:** update tool helm (4.2.1 → 4.2.2) ([#127](https://github.com/home-operations/kopiur/issues/127)) ([16f6128](https://github.com/home-operations/kopiur/commit/16f6128f9d8e9b6fef259cb5f95f8cc983794ff0))

### Code Refactoring

- **chart:** rename templates to .tpl ([#129](https://github.com/home-operations/kopiur/issues/129)) ([9baba0b](https://github.com/home-operations/kopiur/commit/9baba0bca11e2b2e455155b80548d8b607d02718))

## [0.4.8](https://github.com/home-operations/kopiur/compare/0.4.7...0.4.8) (2026-06-16)

### Features

- **repository:** warn on too-many-index-blobs + self-heal stale maintenance owner ([#122](https://github.com/home-operations/kopiur/issues/122)) ([2365249](https://github.com/home-operations/kopiur/commit/2365249e3fa0152153026c852aeb50df35d40fc2))

### Bug Fixes

- **docker:** tolerate a v-prefixed KOPIA_VERSION so image builds don't 404 ([5cf2df2](https://github.com/home-operations/kopiur/commit/5cf2df2ea850c17c6ca150976faaca3526bffad0))
- **restore:** complete the populator rebind when the mover stamps Completed early ([#121](https://github.com/home-operations/kopiur/issues/121)) ([19b6412](https://github.com/home-operations/kopiur/commit/19b6412328a2a204058d96fc40e6ac450b4df3a9))

### Miscellaneous Chores

- **krew:** kopiur 0.4.7 manifest ([01c6234](https://github.com/home-operations/kopiur/commit/01c62346dad1e969c4c083da4216c382cc565cb7))
- **mise:** update tool kopia (0.23.0 → v0.23.1) ([#120](https://github.com/home-operations/kopiur/issues/120)) ([88edf8c](https://github.com/home-operations/kopiur/commit/88edf8cfba29f9b04bbf4dfb45c8fae48f41e2c6))
- **mise:** update tool oxfmt (0.54.0 → 0.55.0) ([#119](https://github.com/home-operations/kopiur/issues/119)) ([5891810](https://github.com/home-operations/kopiur/commit/5891810983e8e6d3ece921aa31f4281c707c4764))

## [0.4.7](https://github.com/home-operations/kopiur/compare/0.4.6...0.4.7) (2026-06-15)

### Features

- **mover:** add some tests for the podStartupDeadlineSeconds ([a7daba9](https://github.com/home-operations/kopiur/commit/a7daba99b55e25d757e99716445986cbbc6706a4))
- **mover:** support and create podStartupDeadlineSeconds ([3b6b362](https://github.com/home-operations/kopiur/commit/3b6b362c7140228c50e44d3f78ff1348d412f1d5))
- **restore:** implement target.populator volume-populator handshake ([#117](https://github.com/home-operations/kopiur/issues/117)) ([e7aba93](https://github.com/home-operations/kopiur/commit/e7aba939bb66bc0e252065bc4a6b058cc9dbcc6f))
- **tests:** I love having to fix this NFS test ([27f1e2f](https://github.com/home-operations/kopiur/commit/27f1e2f2bb4decdff67f53c79c4897fde543e11b))
- **tests:** maybe finally fix the NFS E2E tests? ([2be6717](https://github.com/home-operations/kopiur/commit/2be6717496dcca52ec3f543f7ac38c8f2435cfec))
- **tests:** update e2e tests to also cleanup kind ([ba44e10](https://github.com/home-operations/kopiur/commit/ba44e10eadac31dfca620198f1f74389ee979a8e))

### Bug Fixes

- **dev:** update mise e2e commands ([458f688](https://github.com/home-operations/kopiur/commit/458f688246800e3602ee73a494000c8b78d5bac9))
- **tests:** also cleanup tests ([3de8beb](https://github.com/home-operations/kopiur/commit/3de8beb3f042fc44b494a2224e165270a266fc33))

### Miscellaneous Chores

- **krew:** kopiur 0.4.6 manifest ([66e03e5](https://github.com/home-operations/kopiur/commit/66e03e5149ff782da5e1fd10b86ce25f6716f6d7))

## [0.4.6](https://github.com/home-operations/kopiur/compare/0.4.5...0.4.6) (2026-06-15)

### Features

- **nfs:** support podsecuritycontext for server too ([#109](https://github.com/home-operations/kopiur/issues/109)) ([ed2fe8b](https://github.com/home-operations/kopiur/commit/ed2fe8be0342fef7ea7101b49253e2b2b60905a4))
- **server:** support read-only server ([#108](https://github.com/home-operations/kopiur/issues/108)) ([e317480](https://github.com/home-operations/kopiur/commit/e31748045a60abedebc3ca78de29c7590e36a1fe))

### Bug Fixes

- **e2e:** isolate NFS consumers from the group-restricted grouprepo subdir ([167e2ec](https://github.com/home-operations/kopiur/commit/167e2ec3ba44b4a331f41d5745f616af097916ce))

### Miscellaneous Chores

- **krew:** kopiur 0.4.5 manifest ([b9455a2](https://github.com/home-operations/kopiur/commit/b9455a2ce39cf85d9efbf6cfecabf25a1bab7ae5))

## [0.4.5](https://github.com/home-operations/kopiur/compare/0.4.4...0.4.5) (2026-06-14)

### Features

- **observability:** refresh dashboard + implement snapshot verified-timestamp metric ([#106](https://github.com/home-operations/kopiur/issues/106)) ([4b962d1](https://github.com/home-operations/kopiur/commit/4b962d182c844f6954fb0569c7129ccd92911266))

### Bug Fixes

- **deps:** update rust crate time (0.3.47 → 0.3.49) ([#94](https://github.com/home-operations/kopiur/issues/94)) ([c62518a](https://github.com/home-operations/kopiur/commit/c62518abc2e6433368f702fa13415f15c7fdec11))

### Miscellaneous Chores

- **krew:** kopiur 0.4.4 manifest ([226f7b9](https://github.com/home-operations/kopiur/commit/226f7b971657dbddc31878bed683144b9080adb2))
- **mise:** update tool aqua:astral-sh/uv (0.9.9 → 0.11.21) ([#62](https://github.com/home-operations/kopiur/issues/62)) ([d537044](https://github.com/home-operations/kopiur/commit/d537044712160ed8d39a32dca8dde3b233dcfdb2))
- **mise:** update tool helm (4.2.0 → 4.2.1) ([#96](https://github.com/home-operations/kopiur/issues/96)) ([63c7df2](https://github.com/home-operations/kopiur/commit/63c7df28fc206a7c733e5c945a530267b8d458ca))
- **mise:** update tool kubectl (1.36.1 → 1.36.2) ([#95](https://github.com/home-operations/kopiur/issues/95)) ([e055a1e](https://github.com/home-operations/kopiur/commit/e055a1ef86cfa51ad0810a1bf7e0b71f8c46e3b3))

## [0.4.4](https://github.com/home-operations/kopiur/compare/0.4.3...0.4.4) (2026-06-14)

### Bug Fixes

- **controller:** don't reap staged source until the mover Job is terminal ([#103](https://github.com/home-operations/kopiur/issues/103)) ([#104](https://github.com/home-operations/kopiur/issues/104)) ([fed3344](https://github.com/home-operations/kopiur/commit/fed3344c6f0bfad4d45d682c062ffe55a9694dda))

### Miscellaneous Chores

- **krew:** kopiur 0.4.3 manifest ([561587b](https://github.com/home-operations/kopiur/commit/561587b8a5c5cd95a873d59ef5e48a2b83d5c670))

## [0.4.3](https://github.com/home-operations/kopiur/compare/0.4.2...0.4.3) (2026-06-14)

### Features

- **ui:** implement kopia ui...for now ([#100](https://github.com/home-operations/kopiur/issues/100)) ([f70eda5](https://github.com/home-operations/kopiur/commit/f70eda5782d88e7f396f7a5c4dc80427dba0cb39))

### Miscellaneous Chores

- **krew:** kopiur 0.4.2 manifest ([89ec6da](https://github.com/home-operations/kopiur/commit/89ec6da4204b5405962fc0a7f1b357ff455a0a78))

## [0.4.2](https://github.com/home-operations/kopiur/compare/0.4.1...0.4.2) (2026-06-13)

### Bug Fixes

- **docs:** also reorg docs ([659c5ac](https://github.com/home-operations/kopiur/commit/659c5acf028afae7559958ced7e9d248b12b5a25))

### Performance Improvements

- **controller:** cut RAM — mimalloc, capped worker pool, scoped/metadata watches ([aa55b0d](https://github.com/home-operations/kopiur/commit/aa55b0d5ab2202dcfa039085e4d3a267df02bdd4))

### Miscellaneous Chores

- **krew:** kopiur 0.4.1 manifest ([fe19db7](https://github.com/home-operations/kopiur/commit/fe19db770d1c35b15edf42154e5cf2c5f522ecd7))

## [0.4.1](https://github.com/home-operations/kopiur/compare/0.4.0...0.4.1) (2026-06-13)

### Features

- **credentials:** support the use of a cloud object-store ([776aa3a](https://github.com/home-operations/kopiur/commit/776aa3af8667cbab3798b84b396abbb79187366b))
- **docs:** add a ton more docs too for walkthroughs ([0e2f134](https://github.com/home-operations/kopiur/commit/0e2f134efa606546814c0e3a74f0e6de981d5b77))
- **krew:** support more volsync kopia migration using CLI ([24a9bf2](https://github.com/home-operations/kopiur/commit/24a9bf20e22e6390cba7cb18c8d9aacf858531a1))
- **tests:** also update e2e ([3b2447e](https://github.com/home-operations/kopiur/commit/3b2447ead2323d8d71f849f40b72a8e5498c68e7))

### Bug Fixes

- **catalog:** scan on spec change + preserve mover snapshot id in the Ready heal ([064d11a](https://github.com/home-operations/kopiur/commit/064d11aaa8fcad2d67a315206b0d9365bf7ba44c))
- **dev:** resolve issue with doc build script ([762af2e](https://github.com/home-operations/kopiur/commit/762af2ec161966e5e532499f18dd5f7d0140452d))
- **reconcile:** continue to not cook CPUs ([0c1e8a7](https://github.com/home-operations/kopiur/commit/0c1e8a72d1df3cd4061dbe6c41c6c6a621265770))
- **reconcile:** shrink controller debounce so terminal heal isn't sta… ([#98](https://github.com/home-operations/kopiur/issues/98)) ([b4241aa](https://github.com/home-operations/kopiur/commit/b4241aae0f711ff6c422cd39c92678ef6f86d250))
- **reconcile:** try to stop making clusters toasty ([de0ba00](https://github.com/home-operations/kopiur/commit/de0ba003f5194bb85e923bc0d165681335b05330))
- **restore:** kstatus Ready conditions on every phase transition + mover-stamp heal ([a43af02](https://github.com/home-operations/kopiur/commit/a43af02f99564a935ee012a4d510c3a6152c4e24))

### Miscellaneous Chores

- **krew:** kopiur 0.4.0 manifest ([182a456](https://github.com/home-operations/kopiur/commit/182a45631b538f292e3e139780e8fe8208bb8062))

## [0.4.0](https://github.com/home-operations/kopiur/compare/0.3.5...0.4.0) (2026-06-12)

### ⚠ BREAKING CHANGES

- **github-action:** Update action codecov/codecov-action (v6.0.2 → v7.0.0) ([#61](https://github.com/home-operations/kopiur/issues/61))

### Features

- **bootstrap:** of course explicitly own the bootstrap job as well ([7edb295](https://github.com/home-operations/kopiur/commit/7edb2957935e20034372b7249f09edddb715b717))
- **deps:** update rust crate insta (1.47.2 → 1.48.0) ([#87](https://github.com/home-operations/kopiur/issues/87)) ([592b892](https://github.com/home-operations/kopiur/commit/592b89220b187221d719cdd248603f585055cf80))
- **reconcile:** resolve issue where resources are reconciled outside of their window ([1d7a82b](https://github.com/home-operations/kopiur/commit/1d7a82b9429345bcbd2dd6d365d54a45001cd304))
- **src:** add some more documentation around e2e and cli ([d4cbe9c](https://github.com/home-operations/kopiur/commit/d4cbe9c847e281a7c30f8cc8f55f42fdc818f377))

### Bug Fixes

- **deps:** update rust crate http (1.4.1 → 1.4.2) ([#69](https://github.com/home-operations/kopiur/issues/69)) ([f7ac524](https://github.com/home-operations/kopiur/commit/f7ac524ab3a2099df33ab41c6d953fe501e74a65))
- **dev:** try to fix cargo lock ([f093a05](https://github.com/home-operations/kopiur/commit/f093a05910a8df28f67fb574a54eb3e92ae5ce72))

### Miscellaneous Chores

- **deps:** lock file maintenance ([#55](https://github.com/home-operations/kopiur/issues/55)) ([15e6338](https://github.com/home-operations/kopiur/commit/15e6338187da320ab6842b54b65ccc7fd975e1bb))
- **krew:** kopiur 0.3.5 manifest ([be4db12](https://github.com/home-operations/kopiur/commit/be4db1271da71015675186675267187074bebac3))

### Continuous Integration

- **github-action:** Update action codecov/codecov-action (v6.0.2 → v7.0.0) ([#61](https://github.com/home-operations/kopiur/issues/61)) ([4629018](https://github.com/home-operations/kopiur/commit/4629018619acb0d4b94e56b3f9893e0d9d105e9d))

## [0.3.5](https://github.com/home-operations/kopiur/compare/0.3.4...0.3.5) (2026-06-12)

### Features

- **ci:** append a `v` so that krew is happy ([6455a54](https://github.com/home-operations/kopiur/commit/6455a54dbdbf6ac395956627deb31637a23b4be5))

### Miscellaneous Chores

- **krew:** kopiur 0.3.4 manifest ([9ee83e5](https://github.com/home-operations/kopiur/commit/9ee83e57971c4a40abb0a5f93ee0aeb81790e981))

## [0.3.4](https://github.com/home-operations/kopiur/compare/0.3.3...0.3.4) (2026-06-12)

### Features

- **docs:** add docs about rwop ([56f6381](https://github.com/home-operations/kopiur/commit/56f63818b6c6381e7dc0928023af5deb15ca03c5))

## [0.3.3](https://github.com/home-operations/kopiur/compare/0.3.2...0.3.3) (2026-06-11)

### Features

- **csi:** add csi snapshots ([#89](https://github.com/home-operations/kopiur/issues/89)) ([2bf8626](https://github.com/home-operations/kopiur/commit/2bf862607c21c24aad4c21bfd2ca4042c1bbae60))
- **mover:** support rwo and pvcs tied to a node ([#85](https://github.com/home-operations/kopiur/issues/85)) ([8926f94](https://github.com/home-operations/kopiur/commit/8926f946f4c2287dcb7fe4df42be083a5b65206d))

### Bug Fixes

- **readme:** update readme to clarify still under heavy dev ([becf173](https://github.com/home-operations/kopiur/commit/becf173fa404028794987864e7f2667bdf0b97fb))

## [0.3.2](https://github.com/home-operations/kopiur/compare/0.3.1...0.3.2) (2026-06-11)

### Features

- **docs:** add a ton of docs and comments ([0197546](https://github.com/home-operations/kopiur/commit/01975467a8bae81c21756a23ea3e854048a686de))
- **license:** uhhh idk ([cc78085](https://github.com/home-operations/kopiur/commit/cc78085b04cd45c64f5ef33bf69c59ccd6396b34))

## [0.3.1](https://github.com/home-operations/kopiur/compare/0.3.0...0.3.1) (2026-06-10)

### Bug Fixes

- **mover:** update mover default perms ([c652dac](https://github.com/home-operations/kopiur/commit/c652dacca61c4e45a9b05c24eab5662790584c0b))

## [0.3.0](https://github.com/home-operations/kopiur/compare/0.2.0...0.3.0) (2026-06-10)

### ⚠ BREAKING CHANGES

- **github-action:** Update GitHub Artifact Actions (v7.0.0 → v8.0.1) ([#68](https://github.com/home-operations/kopiur/issues/68))

### Features

- **github-release:** update release helm-unittest/helm-unittest (v1.0.3 → v1.1.1) ([#67](https://github.com/home-operations/kopiur/issues/67)) ([59b0f94](https://github.com/home-operations/kopiur/commit/59b0f94fb99f928f5de7c1412a56a95b9df9dbc4))
- **mise:** update tool cosign (3.0.6 → 3.1.1) ([#76](https://github.com/home-operations/kopiur/issues/76)) ([0d04e85](https://github.com/home-operations/kopiur/commit/0d04e856addecb66a51c836d79eb2fca33bed332))
- **mise:** update tool oxfmt (0.53.0 → 0.54.0) ([#70](https://github.com/home-operations/kopiur/issues/70)) ([07d528d](https://github.com/home-operations/kopiur/commit/07d528d2668ed157fa80095be453e5f22c83ceef))
- **repository:** don't stunlock on encryption setting ([0357aa1](https://github.com/home-operations/kopiur/commit/0357aa1929af78ca0902d60f011ed05939a4b8d1))
- **repository:** if a repo already exists, and we have correct creds - import state ([88a1719](https://github.com/home-operations/kopiur/commit/88a1719dfabd6ee3d3a3db82f5409a4fbc6ee2de))
- **ux:** make sure to not make fields immutable that don't need to be ([f1772b5](https://github.com/home-operations/kopiur/commit/f1772b5fcb70e1f7a0f222d5648ba2a920149e3b))

### Bug Fixes

- **helm:** update the name of `crds.yaml` ([15e79ed](https://github.com/home-operations/kopiur/commit/15e79ed2f35ab11d4b51b0e04cbb3916e34411b6))
- **tests:** have more clear errors and fix broken test ([73eea59](https://github.com/home-operations/kopiur/commit/73eea59e2d302ac6d71576d1cba7dffc4d762f04))

### Continuous Integration

- **github-action:** Update GitHub Artifact Actions (v7.0.0 → v8.0.1) ([#68](https://github.com/home-operations/kopiur/issues/68)) ([67d8cc4](https://github.com/home-operations/kopiur/commit/67d8cc4b117505921496be51df16c6eaa42c7b91))

## [0.2.0](https://github.com/home-operations/kopiur/compare/0.1.14...0.2.0) (2026-06-10)

### ⚠ BREAKING CHANGES

- **docs:** oops I don't know how to use semantic commits correctly

### Features

- **docs:** add to docs for helm chart ([99f9c5d](https://github.com/home-operations/kopiur/commit/99f9c5d02a93110a8c7fd2b869d4e5a596a67115))
- **docs:** oops I don't know how to use semantic commits correctly ([90f28d6](https://github.com/home-operations/kopiur/commit/90f28d6816ef5dc251084f4afb8476a0e75bad27))

### Documentation

- add break and feature adrs ([3f8c0b2](https://github.com/home-operations/kopiur/commit/3f8c0b2b1e1935fc29c1cf90453a8dfc5437e9d3))
- add more cel examples ([f5dc8ec](https://github.com/home-operations/kopiur/commit/f5dc8ec756a4cad6da3f501a43a22e53603adc8e))

## [0.1.14](https://github.com/home-operations/kopiur/compare/0.1.13...0.1.14) (2026-06-09)

### Features

- **docs:** add some more docs too ([7308b9e](https://github.com/home-operations/kopiur/commit/7308b9ee08efb6d892bc7b41288a1c3e1d32c2db))
- **docs:** also update docs for updated securityContext ([a778aad](https://github.com/home-operations/kopiur/commit/a778aadac6bb8c3c8ce08257abb4845b6cbbfad5))
- **security-context:** make sure to update securityContext docs ([8f6aa32](https://github.com/home-operations/kopiur/commit/8f6aa32033de7e9f662a40edd31961ef9358a581))
- **security:** implement fsGroup and more security context fun ([a352b57](https://github.com/home-operations/kopiur/commit/a352b57aa228d8ef0972a67ac7314a2d61eec521))
- **tests:** update e2e values to test projection ([3d3fdbf](https://github.com/home-operations/kopiur/commit/3d3fdbf81a878e518e65c920441de3b0a777ecc0))

## [0.1.13](https://github.com/home-operations/kopiur/compare/0.1.12...0.1.13) (2026-06-08)

### Features

- **docs:** add way more docs for restore ([533a54c](https://github.com/home-operations/kopiur/commit/533a54ceb4e1d3e368e3d8c168804bf726c651f3))
- **restore:** completely ship caching and Restore CRDs ([53a2bbe](https://github.com/home-operations/kopiur/commit/53a2bbea85243b2de9a154248dd5b9af507c0f81))

## [0.1.12](https://github.com/home-operations/kopiur/compare/0.1.11...0.1.12) (2026-06-08)

### Features

- **helm:** oops, secretProjection should be required opt-in ([9e2c849](https://github.com/home-operations/kopiur/commit/9e2c849bdbd9015cf1e5d8cb5b1552c3592293ce))

## [0.1.11](https://github.com/home-operations/kopiur/compare/0.1.10...0.1.11) (2026-06-08)

### Features

- **certs:** allow for self-signed certs instead of cert-manager as an option ([bb9cc5d](https://github.com/home-operations/kopiur/commit/bb9cc5d25e401b083bc95a9c04fbba5597b3d463))
- **certs:** implement tests and rbac for self-managed certs ([b91638a](https://github.com/home-operations/kopiur/commit/b91638a6b691d0a1d792baaee1efd40b5b0b34cc))
- **chart:** helm-docs README + values schema, release-time digest pinning ([#63](https://github.com/home-operations/kopiur/issues/63)) ([0cc4d3c](https://github.com/home-operations/kopiur/commit/0cc4d3c0aaf0602e3de6c6e07a2178f7cdaa7088))
- **dashboards:** support grafana operator dashboard thingy ([eb3b394](https://github.com/home-operations/kopiur/commit/eb3b394360198f3110c7b4e0f67cd4f761e80fd8))
- **docs:** add more useful docs ([93921db](https://github.com/home-operations/kopiur/commit/93921dbe158beb18072935f420487bc8855e6f73))
- **e2e:** preload the nfs image ([811fe3f](https://github.com/home-operations/kopiur/commit/811fe3f1565a359a3f3e92f65a36dfe25ed29ef6))
- **e2e:** update e2e for even more tests ([6a07512](https://github.com/home-operations/kopiur/commit/6a07512101fef353ac6e27f3e9135a71e7c618b1))
- **nfs:** I love e2e tests finding issues ([3488f52](https://github.com/home-operations/kopiur/commit/3488f52f8b66e16834254aaf5c98a18a50b6e8a4))
- **nfs:** support inline nfs to support onedr0p lol ([7c92884](https://github.com/home-operations/kopiur/commit/7c92884c4ef0a7bf200384623ff36703464c29e0))
- **secrets:** default-on secrets projection ([9896667](https://github.com/home-operations/kopiur/commit/9896667dd93268b851c6d5e6705943fceb5b9db7))
- **secrets:** implement secrets projection by default ([1921526](https://github.com/home-operations/kopiur/commit/1921526d1662cb76249559da7cb84ce2e1e9778c))
- **secrets:** jk secret projection is default opt-in ([cf69f61](https://github.com/home-operations/kopiur/commit/cf69f6113e2d16df19c7aa01d720a20ae8df1447))
- **secrets:** move projection into more granular CRDs ([e30f24f](https://github.com/home-operations/kopiur/commit/e30f24f5380a4d68d5394d817f521b5ec59fdbb3))
- **tests:** use a different nfs container for e2e testing ([e4b2816](https://github.com/home-operations/kopiur/commit/e4b28168ca8407617a9849982b17f8cd00491b26))

### Bug Fixes

- **prettier:** please stop messing with the CRDs oxfmt ([6c06aa9](https://github.com/home-operations/kopiur/commit/6c06aa9f2761674d9604c7d0f4973ee78a56066f))

## [0.1.10](https://github.com/home-operations/kopiur/compare/0.1.9...0.1.10) (2026-06-07)

### Features

- **backend:** also update support for various backends ([99d0942](https://github.com/home-operations/kopiur/commit/99d0942ec41cc97aaa5f46cf6a72073d251354f7))
- **docs:** add a slew of backend docs ([6bb1388](https://github.com/home-operations/kopiur/commit/6bb1388fb68672cb9daef014a5556d0c79691050))
- **docs:** create docs for the various backends ([49b19b3](https://github.com/home-operations/kopiur/commit/49b19b391e9236849935edd25b4073184a2a92d9))
- **docs:** migrate documentation site from mdBook to MkDocs Material ([527508c](https://github.com/home-operations/kopiur/commit/527508c9856d37a5353b35ae7e847c04c25f1e00))
- **docs:** promote rustdoc to a top-level header tab ([3c6d3c8](https://github.com/home-operations/kopiur/commit/3c6d3c809e4e4e2f7396b325301b1bdd763d9d89))
- **docs:** surface rustdoc in the MkDocs header ([ecc98a6](https://github.com/home-operations/kopiur/commit/ecc98a6dfb24695c57761a4e6d77362e43ee9344))
- **e2e:** make sure that values are consistent in e2e tests ([f5fe886](https://github.com/home-operations/kopiur/commit/f5fe8867e408ef119016757cc11a4174a14e9101))
- **tests:** implement more thorough e2e testing ([4e0d266](https://github.com/home-operations/kopiur/commit/4e0d26616d554a9a1b8f986d475299a2786b4e0b))
- **tests:** update broken unit test ([60d34be](https://github.com/home-operations/kopiur/commit/60d34beeb5364dd6e7a88c47ca0adc96ead00257))

## [0.1.9](https://github.com/home-operations/kopiur/compare/0.1.8...0.1.9) (2026-06-06)

### Features

- **dev:** update claude documentation skill ([43da6c8](https://github.com/home-operations/kopiur/commit/43da6c882e0ee9a03d153d1648224a8d46b944ad))
- **docs:** add more useful user-facing documentation ([b296ae0](https://github.com/home-operations/kopiur/commit/b296ae07a3e3c12ab33173ade98619a4bfd093a1))
- **e2e:** also add features to e2e tests ([8be3884](https://github.com/home-operations/kopiur/commit/8be388404d57e174dd27014b8d7de300b0d97cc0))
- **sa:** support stronger typing and testing for SA that goes cross namespace ([ff45c39](https://github.com/home-operations/kopiur/commit/ff45c3901cbe73f15c963be14b34bc3ccae03546))
- **tests:** continue to find wild issues through e2e testing, and resolve them ([77c3032](https://github.com/home-operations/kopiur/commit/77c30322fd3c9ad99964a1bf4184a4e42b7fa51c))

### Miscellaneous Chores

- we no longer have auto merge org wide ([23f3d39](https://github.com/home-operations/kopiur/commit/23f3d39768d2e9fe364db1af4369d30eb7c6a2d4))

## [0.1.8](https://github.com/home-operations/kopiur/compare/0.1.7...0.1.8) (2026-06-06)

### Features

- **docs:** add some useful docs ([6abd4f5](https://github.com/home-operations/kopiur/commit/6abd4f5421742d6f02228f7f269119d4ac5905f4))
- **docs:** implement docs for the movers ([b69f445](https://github.com/home-operations/kopiur/commit/b69f445173a88edc2017dc7cf6dfc65f433f0535))
- **docs:** take that mise ([ed2d9e2](https://github.com/home-operations/kopiur/commit/ed2d9e273ddb7f0f81c97285aa03a09140900a77))
- **maintenance:** make maintenance...actually do something ([e58232d](https://github.com/home-operations/kopiur/commit/e58232dacc1bcf056af82363fb767ab5aee6c4bc))
- **mover:** actually use secrets in movers and get rbac for it ([c8ab1de](https://github.com/home-operations/kopiur/commit/c8ab1deb9aa0a0b56ef1771d2a28571b99f9505d))
- **movers:** implement privileged movers ([334a9a5](https://github.com/home-operations/kopiur/commit/334a9a5919952e241883059f4ca375b813bac45a))
- **tests:** make sure to implement tests for updated rbac ([bb2a118](https://github.com/home-operations/kopiur/commit/bb2a118850eabc7b9d0ee9c3429ab897433a613c))

## [0.1.7](https://github.com/home-operations/kopiur/compare/0.1.6...0.1.7) (2026-06-06)

### Features

- **controller:** make sure not to spam the kube api every 0.33s ([9c4ca18](https://github.com/home-operations/kopiur/commit/9c4ca1817da9a34ade0530f77b67b0d768e3176f))
- **test:** create test to make sure we don't spam kube api ([2556258](https://github.com/home-operations/kopiur/commit/25562581ae099daba8b74d09c691ca6bfa71eab0))

### Miscellaneous Chores

- update rlspls config ([f9f4c70](https://github.com/home-operations/kopiur/commit/f9f4c707f1c43cd9deca761e058ebedfa3b931e1))

## [0.1.6](https://github.com/home-operations/kopiur/compare/0.1.5...0.1.6) (2026-06-06)

### Bug Fixes

- **deps:** update rust crate chrono (0.4.44 → 0.4.45) ([#46](https://github.com/home-operations/kopiur/issues/46)) ([30effc4](https://github.com/home-operations/kopiur/commit/30effc4a8eadab58fe26b4c41f9adbae6f9630a9))

## [0.1.5](https://github.com/home-operations/kopiur/compare/0.1.4...0.1.5) (2026-06-05)

### Features

- **errors:** provide more useful errors ([469947a](https://github.com/home-operations/kopiur/commit/469947aa00b460b145b050b3ef2cd15e74f2cf93))
- **tests:** also update tests so this writeable dir issue doesn't come back ([a6196f9](https://github.com/home-operations/kopiur/commit/a6196f912dce3cee82a9218f8dcdaa7ed4b7fa9c))

### Bug Fixes

- **controller:** make sure to mount writable paths for kopia ([f9fd3d5](https://github.com/home-operations/kopiur/commit/f9fd3d56d0543907ce07530fcf9ef2c4b1612ae1))

## [0.1.4](https://github.com/home-operations/kopiur/compare/0.1.3...0.1.4) (2026-06-05)

### Features

- **docs:** continue implementing rustdocs in crates ([b60b86a](https://github.com/home-operations/kopiur/commit/b60b86a7813510c9d73c8602b3499f480438c390))
- **docs:** make mdbook happy ([6d7f3d2](https://github.com/home-operations/kopiur/commit/6d7f3d2916470a2e241ca16633ff7a30eb9f88f6))
- **docs:** publish mdBook + rustdoc site to GitHub Pages ([74d7518](https://github.com/home-operations/kopiur/commit/74d7518a2dd6e6d382337c3abda6674dcbf3c85f))
- **docs:** serve docs site from kopiur.home-operations.com ([51d9ace](https://github.com/home-operations/kopiur/commit/51d9ace809125c42cb76aeecab4478a7cd0ac99a))
- **errors:** implement more error capturing for ease of use ([7fb10a1](https://github.com/home-operations/kopiur/commit/7fb10a1516662a0e9debe38b0d7e1267005de218))

### Bug Fixes

- **e2e:** resolve e2e errors for non-terminating pods ([cc83f67](https://github.com/home-operations/kopiur/commit/cc83f67b047c0bf851eccfb9e8d4475a5afeeafd))
- **mise:** try to resolve merge conflicts, again ([2b17028](https://github.com/home-operations/kopiur/commit/2b170282e1969dab4275b0608f34401bc41bdb22))

## [0.1.3](https://github.com/home-operations/kopiur/compare/0.1.2...0.1.3) (2026-06-04)

### Features

- **import:** allow Repository CRDs to be bootstrapped and imported ([b95d719](https://github.com/home-operations/kopiur/commit/b95d719b0741e4feb4d79de58dad1273d0cdb59f))
- **logs:** add some useful stdout logging to each container ([e44a9ca](https://github.com/home-operations/kopiur/commit/e44a9caf98aed5918bae0ef1a631a8b7ff93dfe3))
- **maintenance:** enable maintenance by default, but obviously allow overrides ([#48](https://github.com/home-operations/kopiur/issues/48)) ([c193929](https://github.com/home-operations/kopiur/commit/c193929a55f33bc06168febd51984a02921ebdba))

## [0.1.2](https://github.com/home-operations/kopiur/compare/0.1.1...0.1.2) (2026-06-04)

### Features

- **controller:** also add warning events if maintenace isn't configured ([5ba636b](https://github.com/home-operations/kopiur/commit/5ba636bcec78527bb267bc6aef1f293a6375ff5c))
- **rbac:** gonna need increased rbac perms for kubernetes event api push ([2f9f0a5](https://github.com/home-operations/kopiur/commit/2f9f0a5a47e992c270adf7d86221e583278a0735))

### Bug Fixes

- **mise:** pin rust to 1.95.0; correct renovate mise packageNames ([#36](https://github.com/home-operations/kopiur/issues/36)) ([5956f32](https://github.com/home-operations/kopiur/commit/5956f3249fe34ffbf35ce3d7eb98d4c69117b263))
- **schedule:** make sure to support `runOnCreate` ([0ebf046](https://github.com/home-operations/kopiur/commit/0ebf0463b3119599484b9e95dc4a2df03ac408d6))

### Miscellaneous Chores

- add 'cargo-llvm-cov' and 'cargo-deny' to package rules ([10db21b](https://github.com/home-operations/kopiur/commit/10db21b6c99be7c73b1014a29de1da1f37ffeedb))
- **mise:** lock file maintenance tool ([#38](https://github.com/home-operations/kopiur/issues/38)) ([31d117e](https://github.com/home-operations/kopiur/commit/31d117efb23b22b8efbd6931f9ddf03c703d7828))

## [0.1.1](https://github.com/home-operations/kopiur/compare/0.1.0...0.1.1) (2026-06-04)

### Features

- **charts:** bump up values for mem so e2e tests don't choke ([5fdace6](https://github.com/home-operations/kopiur/commit/5fdace6cf993de9a0a09a73494a3999f49974a20))
- **ci:** resolve broken release ci ([acd5fe7](https://github.com/home-operations/kopiur/commit/acd5fe7f8f32988ca787bfd3b065fff1db241402))
- **dev:** change CRD domain ([5eb5b28](https://github.com/home-operations/kopiur/commit/5eb5b28ea6684052dde721cae70866570058f2d5))
- **dev:** just a slight rename ([0a0d7b8](https://github.com/home-operations/kopiur/commit/0a0d7b8774f9cf9e46d412e2fdf4d0208eef1268))
- **dev:** update adr ([a0e37ed](https://github.com/home-operations/kopiur/commit/a0e37edb43d1c7d37cac73b36c067071ce98a69b))
- **dev:** update image prefix ([a41a676](https://github.com/home-operations/kopiur/commit/a41a676ab580ecd36035598cbb7fe4886f1cf468))
- **dev:** yay AGPL ([882445e](https://github.com/home-operations/kopiur/commit/882445e1d23f04a9755ca603ae448e036cbeed59))
- **everything:** also implement working e2e ([8a33b1c](https://github.com/home-operations/kopiur/commit/8a33b1c9fcbc50060e21601023188e2a9a1bbeb7))
- **everything:** implement the basics of the repo ([635ed2c](https://github.com/home-operations/kopiur/commit/635ed2cad321a9b4c9297a6145bc5b0394b982f5))
- **metrics:** also add docs for metrics addition ([1ac6f5e](https://github.com/home-operations/kopiur/commit/1ac6f5e24e71f6ddf642ed4a6109ebf9c9c28a8e))

### Bug Fixes

- **ci:** resolve issue with license in cargo-deny ([079002f](https://github.com/home-operations/kopiur/commit/079002fe51892e77d61bbcfe824b40008fdd8a40))
- **dev:** well I guess I got burnt on that merge conflict ([e2f3818](https://github.com/home-operations/kopiur/commit/e2f381871ceca323895230389b2fd6f9da280613))
- use the right trixie image ([c0f0ec5](https://github.com/home-operations/kopiur/commit/c0f0ec5abef853a04a0757aff8db0da6804f273f))

### Documentation

- **adr:** add kopia operator ADRs and kopiur Rust ADR ([caaa8a0](https://github.com/home-operations/kopiur/commit/caaa8a0ce647f8ca134bb5c69147dd201e0230bf))

### Miscellaneous Chores

- add mise and dotfiles ([#31](https://github.com/home-operations/kopiur/issues/31)) ([6ff63a8](https://github.com/home-operations/kopiur/commit/6ff63a8ce480627aa4ca6b4ccbff8eeeef1b2761))
- bring workflows up to the DAF ([#32](https://github.com/home-operations/kopiur/issues/32)) ([64666c3](https://github.com/home-operations/kopiur/commit/64666c3a8c53e9dcb496b73590c642f3145cfbb1))
- **deps:** lock file maintenance ([#30](https://github.com/home-operations/kopiur/issues/30)) ([940cc92](https://github.com/home-operations/kopiur/commit/940cc92a68188828783c1b50c8258143eb5506ef))
- update Dockerfiles to trixy ([f55e1ff](https://github.com/home-operations/kopiur/commit/f55e1ff89a1d1a7ed21fb8644a21e4aec7ad83fd))

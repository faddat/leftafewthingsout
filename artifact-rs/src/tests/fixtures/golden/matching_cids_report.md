<!-- schema_version: lts-artifact/v1; report_kind: matching_cids -->
# Local IPFS CID match audit

Local snapshot report; 3 matching rows. Identical bytes do not establish authorship, derivation, or misconduct. Normalized matches use a text heuristic, not Lean semantic equivalence.

| match_type | faddat_source | faddat_ref | faddat_path | other_source | other_path | exact_cidv1 | norm_cidv1 | bytes | norm_chars |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| EXACT | local-faddat | PR#102 | proofs/Alpha.1.lean | upstream-alice | proofs/Alpha.1.lean | bafkreia52xkr6v3324om7s2ldyumavaghef2tp4rytq65u2qfd7ivziugq | bafkreie66dbu3duakwrw35gi62tjh74akjb4f45663fca2ke6tfyc7qjze | 42 | 39 |
| NORMALIZED | local-faddat | PR#104 | reductions/Beta.R1.lean | upstream-bob | reductions/Beta.R1.lean | bafkreiboaueq6lvdlam5pheu24uvl2h7uu7ikaq6jrf6wvl5mjpbircqri | bafkreigfa5h4c6swsr4b6ns66zn3gpsc645se2tplkv2i2ybzmuhnbg3vu | 108 | 101 |
| EXACT | local-faddat | PR#106 | statements/Gamma.2.lean | upstream-carol | statements/Gamma.2.lean | bafkreicucxmgkgljnjbhxeon7uzefroguef4pytbece7purnv7ad7mqxau | bafkreic2ne6mewqqnuqjici3f2zcunl4qr37mwpsaf76izzijm6pdmat6u | 1122 | 1121 |

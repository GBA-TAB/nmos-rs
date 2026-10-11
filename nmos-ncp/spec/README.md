# Vendored NMOS control models

- `ms-05-02/`: AMWA MS-05-02 (NMOS Control Framework) v1.0.x, `models/classes` and
  `models/datatypes`, from https://github.com/AMWA-TV/ms-05-02 (Apache-2.0).
- `monitoring/`: the "Monitoring" NMOS Control Feature Set (BCP-008-01 / BCP-008-02 classes and
  datatypes), from https://github.com/AMWA-TV/nmos-control-feature-sets `monitoring/models`
  (Apache-2.0).
- `vendor/`: ours. Derived monitor classes with per-channel audio presence and peak levels
  (authority key 0: an organization without a CID / OUI, MS-05-02 "Framework", non-standard class
  ids).

The class manager serves these files as they are: the descriptors a client reads are AMWA's own.
Fetched 2026-10-11.

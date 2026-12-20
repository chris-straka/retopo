# retopo human lane `2026-12-20-holefix` (226a82fb, 2026-12-20T14:49:43)

8 CC0 MPFB2 characters as scan-style soups (voxel 1/200 height + noise), scored against the noise-free outer skin. irr = irregular vertices %; ang = mean |corner - 90| deg; dist = two-sided surface distance, % of diagonal; nonq = non-quad faces.

## 2000 quads

| tool | quads | nonq | irr % | ang deg | dist mean % | dist max % | seconds | ok |
|---|---|---|---|---|---|---|---|---|
| retopo | 2138 | 2 | 5.8 | 8.9 | 0.122 | 2.54 | 15.5 | 8/8 |
| quadriflow | 1627 | 0 | 5.7 | 12.2 | 0.273 | 8.79 | 2.8 | 8/8 |

## 5000 quads

| tool | quads | nonq | irr % | ang deg | dist mean % | dist max % | seconds | ok |
|---|---|---|---|---|---|---|---|---|
| retopo | 5170 | 3 | 2.9 | 7.0 | 0.048 | 1.37 | 16.0 | 8/8 |
| quadriflow | 4236 | 0 | 2.7 | 10.1 | 0.096 | 4.13 | 4.4 | 8/8 |


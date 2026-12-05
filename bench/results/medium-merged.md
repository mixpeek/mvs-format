### cohere_medium_1m (1,000,000 rows), 2026-12-05

Link shaping when on: 20.0 ms first byte, 100.0 MB/s per connection. Queries per cell: 30 (indexed), 20 (scan). Each query cold.

| format | workload | target | params | recall@10 | round trips | GETs | MB read | p50 / p95 ms (off) | p50 / p95 ms (on) |
|---|---|---|---|---|---|---|---|---|---|
| mvs-rq4-pinned | W1:none | 0.9, 0.95 | {"budget": 12000000, "rerank": 24} | 0.933 | 3.0 | 53.9 | 14.6 | 291 / 374 | 346 / 426 |
| mvs-rq4-pinned | W2:head_1p | 0.9, 0.95 | {"budget": 12000000, "rerank": 24} | 0.933 | 3.0 | 56.9 | 14.9 | 280 / 347 | 370 / 479 |
| mvs-rq4-pinned | W2:tail_1p | 0.9, 0.95 | {"budget": 12000000, "rerank": 24} | 0.997 | 3.0 | 25.2 | 6.8 | 188 / 271 | 308 / 409 |
| mvs-rq4-pinned | W3:label_p50 | 0.9 | {"budget": 12000000, "rerank": 24} | 0.933 | 3.0 | 58.6 | 18.6 | 471 / 561 | 490 / 636 |
| mvs-rq4-pinned | W3:label_p50 | 0.95 | {"budget": 12000000, "rerank": 48} | 0.940 | 3.0 | 72.4 | 18.8 | 422 / 528 | 491 / 591 |
| mvs-rq4-pinned | W3:label_p10 | 0.9 | {"budget": 12000000, "rerank": 24} | 0.887 | 3.0 | 61.9 | 15.3 | 270 / 317 | 356 / 447 |
| mvs-rq4-pinned | W3:label_p10 | 0.95 | {"budget": 24000000, "rerank": 24} | 0.937 | 3.0 | 95.9 | 27.4 | 394 / 513 | 506 / 576 |
| mvs-rq4-pinned | W3:label_p1 | 0.9, 0.95 | {"budget": 12000000, "rerank": 24} | 0.983 | 3.0 | 28.4 | 6.3 | 163 / 198 | 263 / 303 |
| mvs-rq4-pinned | W3:label_p01 | 0.9, 0.95 | {"budget": 12000000, "rerank": 24} | 1.000 | 3.0 | 28.9 | 2.7 | 103 / 125 | 187 / 220 |
| mvs-rq4 | W1:none | 0.9 | {"budget": 12000000, "rerank": 16} | 0.910 | 5.0 | 52.5 | 14.5 | 147 / 168 | 277 / 300 |
| mvs-rq4 | W1:none | 0.95 | {"budget": 12000000, "rerank": 24} | 0.933 | 5.0 | 56.9 | 14.6 | 180 / 226 | 374 / 439 |
| mvs-rq4 | W2:head_1p | 0.9 | {"budget": 12000000, "rerank": 16} | 0.910 | 5.0 | 55.4 | 14.8 | 234 / 277 | 373 / 429 |
| mvs-rq4 | W2:head_1p | 0.95 | {"budget": 12000000, "rerank": 24} | 0.933 | 5.0 | 59.9 | 14.9 | 253 / 305 | 371 / 456 |
| mvs-rq4 | W2:tail_1p | 0.9, 0.95 | {"budget": 12000000, "rerank": 16} | 0.960 | 5.0 | 22.0 | 6.8 | 139 / 153 | 299 / 318 |
| mvs-rq4 | W3:label_p50 | 0.9 | {"budget": 12000000, "rerank": 24} | 0.933 | 5.0 | 61.6 | 18.6 | 272 / 374 | 475 / 516 |
| mvs-rq4 | W3:label_p50 | 0.95 | {"budget": 12000000, "rerank": 48} | 0.940 | 5.0 | 75.4 | 18.8 | 338 / 391 | 489 / 566 |
| mvs-rq4 | W3:label_p10 | 0.9 | {"budget": 12000000, "rerank": 16} | 0.873 | 5.0 | 58.0 | 15.3 | 204 / 260 | 322 / 357 |
| mvs-rq4 | W3:label_p10 | 0.95 | {"budget": 24000000, "rerank": 24} | 0.937 | 5.0 | 98.9 | 27.4 | 318 / 365 | 449 / 514 |
| mvs-rq4 | W3:label_p1 | 0.9, 0.95 | {"budget": 12000000, "rerank": 16} | 0.963 | 5.0 | 23.6 | 6.2 | 125 / 144 | 296 / 315 |
| mvs-rq4 | W3:label_p01 | 0.9, 0.95 | {"budget": 12000000, "rerank": 16} | 0.980 | 5.0 | 23.9 | 2.6 | 75 / 95 | 198 / 224 |
| mvs-rq4 | W4:none | hydrated | {"budget": 12000000, "rerank": 24} | 0.933 | 6.0 | 67.8 | 14.9 | | 379 / 422 |
| mvs-rq4 | W4:label_p50 | hydrated | {"budget": 12000000, "rerank": 48} | 0.940 | 6.0 | 86.3 | 19.1 | | 586 / 702 |
| mvs-rq4 | W4:label_p10 | hydrated | {"budget": 24000000, "rerank": 24} | 0.937 | 6.0 | 109.8 | 27.7 | | 585 / 707 |
| mvs-rq4 | W4:label_p1 | hydrated | {"budget": 12000000, "rerank": 16} | 0.963 | 6.0 | 34.4 | 6.6 | | 341 / 377 |
| mvs-rq4 | W4:label_p01 | hydrated | {"budget": 12000000, "rerank": 16} | 0.980 | 6.0 | 34.8 | 3.0 | | 263 / 279 |
| lance-ivfpq-m96 | W1:none | 0.9 | {"nprobes": 32, "refine_factor": 5} | 0.893 | 19.5 | 143.3 | 8.0 | 335 / 402 | 890 / 1,020 |
| lance-ivfpq-m96 | W1:none | 0.95 | {"nprobes": 64, "refine_factor": 10} | 0.950 | 25.7 | 259.0 | 11.8 | 398 / 445 | 1,292 / 1,411 |
| lance-ivfpq-m96 | W2:head_1p | 0.9 | {"nprobes": 32, "refine_factor": 5} | 0.893 | 15.8 | 151.3 | 12.9 | 341 / 398 | 962 / 1,075 |
| lance-ivfpq-m96 | W2:head_1p | 0.95 | {"nprobes": 64, "refine_factor": 20} | 0.957 | 22.4 | 366.6 | 16.9 | 595 / 708 | 1,458 / 1,671 |
| lance-ivfpq-m96 | W2:tail_1p | 0.9 | {"nprobes": 64, "refine_factor": 10} | 0.880 | 19.0 | 240.3 | 12.4 | 756 / 915 | 1,677 / 1,852 |
| lance-ivfpq-m96 | W2:tail_1p | 0.95 | {"nprobes": 128, "refine_factor": 20} | 0.943 | 28.4 | 419.3 | 21.4 | 1,028 / 1,244 | 2,560 / 2,933 |
| lance-ivfpq-m96 | W3:label_p50 | 0.9 | {"nprobes": 32, "refine_factor": 10} | 0.887 | 16.8 | 198.2 | 8.4 | 303 / 377 | 911 / 949 |
| lance-ivfpq-m96 | W3:label_p50 | 0.95 | {"nprobes": 64, "refine_factor": 10} | 0.943 | 24.0 | 264.4 | 12.0 | 430 / 506 | 1,308 / 1,435 |
| lance-ivfpq-m96 | W3:label_p10 | 0.9 | {"nprobes": 32, "refine_factor": 5} | 0.893 | 17.2 | 148.5 | 8.2 | 264 / 380 | 862 / 990 |
| lance-ivfpq-m96 | W3:label_p10 | 0.95 | {"nprobes": 64, "refine_factor": 10} | 0.940 | 22.9 | 264.5 | 11.9 | 446 / 664 | 1,266 / 1,389 |
| lance-ivfpq-m96 | W3:label_p1 | 0.9 | {"nprobes": 64, "refine_factor": 10} | 0.853 | 22.2 | 264.8 | 11.9 | 560 / 650 | 1,263 / 1,364 |
| lance-ivfpq-m96 | W3:label_p1 | 0.95 | {"nprobes": 128, "refine_factor": 5} | 0.880 | 32.7 | 345.3 | 18.8 | 683 / 810 | 1,919 / 2,216 |
| lance-ivfpq-m96 | W3:label_p01 | 0.9 | {"nprobes": 256, "refine_factor": 10} | 0.910 | 46.8 | 652.2 | 33.3 | 1,310 / 1,686 | 3,641 / 3,763 |
| lance-ivfpq-m96 | W3:label_p01 | 0.95 | {"nprobes": 512, "refine_factor": 5} | 0.970 | 77.9 | 1,114.6 | 61.9 | 1,854 / 2,358 | 5,548 / 6,384 |
| lance-ivfpq-m96 | W4:none | hydrated | {"nprobes": 64, "refine_factor": 10} | 0.950 | 24.7 | 270.3 | 11.9 | | 1,386 / 1,511 |
| lance-ivfpq-m96 | W4:label_p50 | hydrated | {"nprobes": 64, "refine_factor": 10} | 0.943 | 21.7 | 275.2 | 12.0 | | 1,330 / 1,466 |
| lance-ivfpq-m96 | W4:label_p10 | hydrated | {"nprobes": 64, "refine_factor": 10} | 0.940 | 21.6 | 275.9 | 12.0 | | 1,415 / 1,564 |
| lance-ivfpq-m96 | W4:label_p1 | hydrated | {"nprobes": 128, "refine_factor": 5} | 0.880 | 32.7 | 356.5 | 18.9 | | 2,006 / 2,179 |
| lance-ivfpq-m96 | W4:label_p01 | hydrated | {"nprobes": 512, "refine_factor": 5} | 0.970 | 85.6 | 1,125.5 | 61.9 | | 5,716 / 6,608 |
| lance-hnswsq | W1:none | 0.9 | {"ef": 128, "nprobes": 4} | 0.897 | 15.4 | 49.4 | 62.9 | 245 / 309 | 823 / 894 |
| lance-hnswsq | W1:none | 0.95 | {"ef": 128, "nprobes": 8} | 0.977 | 15.3 | 75.8 | 122.4 | 334 / 382 | 1,073 / 1,158 |
| lance-hnswsq | W2:head_1p | 0.9 | {"ef": 256, "nprobes": 4} | 0.897 | 10.3 | 57.5 | 67.7 | 286 / 418 | 845 / 916 |
| lance-hnswsq | W2:head_1p | 0.95 | {"ef": 512, "nprobes": 8} | 0.977 | 10.1 | 83.8 | 127.2 | 365 / 439 | 1,140 / 1,248 |
| lance-hnswsq | W2:tail_1p | 0.9 | {"ef": 128, "nprobes": 8} | 0.863 | 12.9 | 75.2 | 122.4 | 361 / 456 | 1,131 / 1,206 |
| lance-hnswsq | W2:tail_1p | 0.95 | {"ef": 256, "nprobes": 16, "refine_factor": 4} | 0.947 | 16.8 | 163.4 | 236.7 | 731 / 846 | 1,897 / 2,107 |
| lance-hnswsq | W3:label_p50 | 0.9 | {"ef": 256, "nprobes": 4} | 0.880 | 12.3 | 54.5 | 63.1 | 284 / 329 | 875 / 940 |
| lance-hnswsq | W3:label_p50 | 0.95 | {"ef": 256, "nprobes": 8} | 0.963 | 11.7 | 80.8 | 122.5 | 437 / 556 | 1,140 / 1,311 |
| lance-hnswsq | W3:label_p10 | 0.9 | {"ef": 256, "nprobes": 4, "refine_factor": 4} | 0.857 | 13.7 | 94.7 | 63.2 | 249 / 281 | 865 / 937 |
| lance-hnswsq | W3:label_p10 | 0.95 | {"ef": 32, "nprobes": 16} | 0.953 | 14.2 | 132.6 | 236.5 | 622 / 696 | 1,800 / 1,894 |
| lance-hnswsq | W3:label_p1 | 0.9 | {"ef": 32, "nprobes": 8} | 0.857 | 12.4 | 81.0 | 122.4 | 344 / 410 | 1,096 / 1,176 |
| lance-hnswsq | W3:label_p1 | 0.95 | {"ef": 32, "nprobes": 16} | 0.927 | 14.2 | 132.4 | 236.4 | 713 / 832 | 1,923 / 2,071 |
| lance-hnswsq | W3:label_p01 | 0.9 | {"ef": 512, "nprobes": 32} | 0.950 | 15.5 | 226.8 | 468.6 | 1,180 / 1,531 | 3,181 / 3,501 |
| lance-hnswsq | W3:label_p01 | 0.95 | {"ef": 256, "nprobes": 32, "refine_factor": 4} | 0.970 | 16.8 | 266.9 | 468.7 | 1,362 / 1,607 | 3,259 / 3,445 |
| lance-hnswsq | W4:none | hydrated | {"ef": 128, "nprobes": 8} | 0.977 | 15.0 | 87.2 | 122.4 | | 1,125 / 1,219 |
| lance-hnswsq | W4:label_p50 | hydrated | {"ef": 256, "nprobes": 8} | 0.963 | 11.9 | 91.7 | 122.6 | | 1,197 / 1,264 |
| lance-hnswsq | W4:label_p10 | hydrated | {"ef": 32, "nprobes": 16} | 0.953 | 15.0 | 144.4 | 236.5 | | 1,932 / 2,131 |
| lance-hnswsq | W4:label_p1 | hydrated | {"ef": 32, "nprobes": 16} | 0.927 | 14.2 | 143.8 | 236.5 | | 1,857 / 1,986 |
| lance-hnswsq | W4:label_p01 | hydrated | {"ef": 256, "nprobes": 32, "refine_factor": 4} | 0.970 | 16.1 | 277.4 | 468.8 | | 3,156 / 3,321 |
| vortex | W1:none | 0.9, 0.95 | exact scan | 1.000 | 6.6 | 169.7 | 2,713.3 | 53,592 / 98,819 | 46,451 / 56,321 |
| vortex | W2:head_1p | 0.9, 0.95 | exact scan | 1.000 | 8.1 | 178.6 | 2,686.4 | 40,387 / 51,373 | 39,714 / 55,952 |
| vortex | W2:tail_1p | 0.9, 0.95 | exact scan | 1.000 | 8.0 | 9.0 | 44.8 | 173 / 203 | 606 / 612 |
| vortex | W3:label_p50 | 0.9, 0.95 | exact scan | 1.000 | 14.0 | 232.6 | 2,717.3 | 17,350 / 24,408 | 17,627 / 21,951 |
| vortex | W3:label_p10 | 0.9, 0.95 | exact scan | 1.000 | 15.8 | 233.8 | 2,716.8 | 5,063 / 6,047 | 6,226 / 6,683 |
| vortex | W3:label_p1 | 0.9, 0.95 | exact scan | 1.000 | 14.8 | 232.8 | 2,706.4 | 4,526 / 4,831 | 6,083 / 6,908 |
| vortex | W3:label_p01 | 0.9, 0.95 | exact scan | 1.000 | 9.1 | 327.1 | 1,678.5 | 3,135 / 3,709 | 4,149 / 4,417 |
| vortex | W4:none | hydrated | exact scan | 1.000 | 11.5 | 174.8 | 2,718.2 | | 52,815 / 69,285 |
| vortex | W4:label_p50 | hydrated | exact scan | 1.000 | 23.1 | 229.8 | 2,721.5 | | 10,062 / 12,759 |
| vortex | W4:label_p10 | hydrated | exact scan | 1.000 | 24.7 | 234.5 | 2,721.3 | | 6,370 / 7,161 |
| vortex | W4:label_p1 | hydrated | exact scan | 1.000 | 19.8 | 237.8 | 2,710.4 | | 6,632 / 7,899 |
| vortex | W4:label_p01 | hydrated | exact scan | 1.000 | 16.1 | 328.2 | 1,719.3 | | 5,660 / 6,092 |
| parquet | W1:none | 0.9, 0.95 | exact scan | 1.000 | 3.9 | 1,406.0 | 2,844.7 | 12,642 / 13,983 | 10,067 / 12,897 |
| parquet | W2:head_1p | 0.9, 0.95 | exact scan | 1.000 | 7.2 | 1,046.0 | 2,862.4 | 10,383 / 13,475 | 9,834 / 12,761 |
| parquet | W2:tail_1p | 0.9, 0.95 | exact scan | 1.000 | 3.9 | 8.0 | 50.5 | 428 / 461 | 866 / 906 |
| parquet | W3:label_p50 | 0.9, 0.95 | exact scan | 1.000 | 6.5 | 1,107.0 | 2,863.5 | 6,889 / 7,837 | 8,990 / 10,551 |
| parquet | W3:label_p10 | 0.9, 0.95 | exact scan | 1.000 | 5.8 | 1,107.0 | 2,863.5 | 7,471 / 8,378 | 8,890 / 10,299 |
| parquet | W3:label_p1 | 0.9, 0.95 | exact scan | 1.000 | 5.5 | 1,107.0 | 2,863.5 | 7,276 / 8,470 | 8,734 / 9,775 |
| parquet | W3:label_p01 | 0.9, 0.95 | exact scan | 1.000 | 8.1 | 1,106.0 | 2,861.9 | 10,342 / 11,433 | 12,212 / 13,036 |
| parquet | W4:none | hydrated | exact scan | 1.000 | 4.7 | 1,406.0 | 2,844.7 | | 11,443 / 13,308 |
| parquet | W4:label_p50 | hydrated | exact scan | 1.000 | 9.9 | 1,126.0 | 2,863.7 | | 12,786 / 15,708 |
| parquet | W4:label_p10 | hydrated | exact scan | 1.000 | 10.3 | 1,126.0 | 2,863.7 | | 13,904 / 16,486 |
| parquet | W4:label_p1 | hydrated | exact scan | 1.000 | 9.4 | 1,126.0 | 2,863.7 | | 12,004 / 16,003 |
| parquet | W4:label_p01 | hydrated | exact scan | 1.000 | 5.2 | 1,125.0 | 2,862.0 | | 10,089 / 10,739 |
| mvs-pinned | W1:none | 0.9 | {"budget": 4000000, "rerank": 128} | 0.930 | 3.0 | 102.2 | 7.6 | 125 / 146 | 248 / 321 |
| mvs-pinned | W1:none | 0.95 | {"budget": 4000000, "rerank": 256} | 0.933 | 3.0 | 147.0 | 9.1 | 282 / 364 | 370 / 519 |
| mvs-pinned | W2:head_1p | 0.9 | {"budget": 4000000, "rerank": 128} | 0.930 | 3.0 | 105.2 | 7.8 | 137 / 196 | 219 / 287 |
| mvs-pinned | W2:head_1p | 0.95 | {"budget": 4000000, "rerank": 256} | 0.933 | 3.0 | 150.1 | 9.4 | 158 / 214 | 234 / 268 |
| mvs-pinned | W2:tail_1p | 0.9, 0.95 | {"budget": 4000000, "rerank": 128} | 0.960 | 3.1 | 102.8 | 4.2 | 146 / 219 | 228 / 261 |
| mvs-pinned | W3:label_p50 | 0.9 | {"budget": 4000000, "rerank": 128} | 0.923 | 3.0 | 113.3 | 11.6 | 221 / 285 | 347 / 499 |
| mvs-pinned | W3:label_p50 | 0.95 | {"budget": 8000000, "rerank": 128} | 0.947 | 3.0 | 148.0 | 15.7 | 426 / 497 | 483 / 565 |
| mvs-pinned | W3:label_p10 | 0.9 | {"budget": 4000000, "rerank": 128} | 0.890 | 3.0 | 132.2 | 8.2 | 195 / 244 | 228 / 265 |
| mvs-pinned | W3:label_p10 | 0.95 | {"budget": 8000000, "rerank": 128} | 0.940 | 3.0 | 168.2 | 12.3 | 188 / 220 | 256 / 270 |
| mvs-pinned | W3:label_p1 | 0.9, 0.95 | {"budget": 4000000, "rerank": 128} | 0.983 | 3.4 | 128.2 | 3.9 | 176 / 231 | 255 / 284 |
| mvs-pinned | W3:label_p01 | 0.9, 0.95 | {"budget": 4000000, "rerank": 128} | 0.997 | 3.2 | 131.6 | 2.6 | 158 / 261 | 260 / 327 |

| format | storage MB | build s | build peak RSS MB | build PUTs | W5 commit p50 ms | PUTs / commit | KB / commit | commit round trips | freshness recall@10 | W5 query p50 ms | W5 query GETs |
|---|---|---|---|---|---|---|---|---|---|---|---|
| mvs-rq4-pinned | 2,525.0 | 345.9 | 9,538.5 | 502 | | | | | | | |
| mvs-rq4 | 2,525.0 | 273.5 | 9,161.6 | 502 | 107 | 1.0 | 288.4 | 2.1 | 0.971 | 349 | 61.5 |
| lance-ivfpq-m96 | 3,190.5 | 227.5 | 5,616.6 | 328 | 202 | 3.0 | 312.7 | 6.0 | 0.980 | 1,229 | 270.4 |
| lance-hnswsq | 4,043.0 | 243.6 | 4,694.6 | 468 | 196 | 3.0 | 312.7 | 6.0 | 0.967 | 1,157 | 96.9 |
| vortex | 2,718.8 | 80.1 | 6,816.0 | 163 | 807 | 1.0 | 275.1 | 3.0 | 1.000 | 67,640 | 181.0 |
| parquet | 2,844.4 | 51.8 | 13,526.5 | 123 | 269 | 1.0 | 286.1 | 1.0 | 1.000 | 10,847 | 1,417.0 |
| mvs-pinned | 2,359.6 | 258.1 | 9,925.6 | 502 | | | | | | | |

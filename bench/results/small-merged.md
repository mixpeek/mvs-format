### cohere_small_100k (100,000 rows), 2026-12-04

Link shaping when on: 20.0 ms first byte, 100.0 MB/s per connection. Queries per cell: 50 (indexed), 20 (scan). Each query cold.

| format | workload | target | params | recall@10 | round trips | GETs | MB read | p50 / p95 ms (off) | p50 / p95 ms (on) |
|---|---|---|---|---|---|---|---|---|---|
| lance-ivfrq | W1:none | 0.9 | {"nprobes": 16, "refine_factor": null} | 0.902 | 16.9 | 54.5 | 6.2 | 192 / 264 | 654 / 729 |
| lance-ivfrq | W1:none | 0.95 | {"nprobes": 32, "refine_factor": 5} | 0.962 | 20.3 | 136.1 | 9.0 | 267 / 349 | 866 / 1,065 |
| lance-ivfrq | W2:head_1p | 0.9 | {"nprobes": 16, "refine_factor": 2} | 0.918 | 14.5 | 79.5 | 6.7 | 347 / 522 | 912 / 1,147 |
| lance-ivfrq | W2:head_1p | 0.95 | {"nprobes": 32, "refine_factor": 2} | 0.962 | 15.4 | 111.7 | 9.3 | 515 / 682 | 1,141 / 1,435 |
| lance-ivfrq | W2:tail_1p | 0.9, 0.95 | {"nprobes": 128, "refine_factor": null} | 0.940 | 24.1 | 285.0 | 23.9 | 522 / 747 | 2,359 / 3,076 |
| lance-ivfrq | W3:label_p50 | 0.9 | {"nprobes": 16, "refine_factor": 5} | 0.886 | 16.3 | 106.0 | 6.5 | 464 / 536 | 965 / 1,268 |
| lance-ivfrq | W3:label_p50 | 0.95 | {"nprobes": 64, "refine_factor": 5} | 0.970 | 22.5 | 202.5 | 14.1 | 567 / 943 | 1,421 / 1,540 |
| lance-ivfrq | W3:label_p10 | 0.9 | {"nprobes": 32, "quantized_refine_factor": 4, "refine_factor": 2} | 0.910 | 19.5 | 108.6 | 8.9 | 479 / 659 | 951 / 1,080 |
| lance-ivfrq | W3:label_p10 | 0.95 | {"nprobes": 64, "refine_factor": 5} | 0.970 | 22.7 | 202.4 | 14.1 | 527 / 619 | 1,504 / 1,755 |
| lance-ivfrq | W3:label_p1 | 0.9, 0.95 | {"nprobes": 128, "refine_factor": 2} | 0.962 | 27.7 | 301.2 | 24.1 | 933 / 1,261 | 2,286 / 2,732 |
| lance-ivfrq | W3:label_p01 | 0.9, 0.95 | {"nprobes": 256, "refine_factor": null} | 0.990 | 34.2 | 537.3 | 44.8 | 1,401 / 1,740 | 3,995 / 4,388 |
| lance-ivfrq | W4:none | hydrated | {"nprobes": 32, "refine_factor": 5} | 0.962 | 18.6 | 141.4 | 9.1 | | 1,130 / 1,276 |
| lance-ivfrq | W4:label_p50 | hydrated | {"nprobes": 64, "refine_factor": 5} | 0.970 | 21.0 | 207.8 | 14.3 | | 1,565 / 1,723 |
| lance-ivfrq | W4:label_p10 | hydrated | {"nprobes": 64, "refine_factor": 5} | 0.970 | 20.5 | 207.9 | 14.3 | | 1,540 / 1,677 |
| lance-ivfrq | W4:label_p1 | hydrated | {"nprobes": 128, "refine_factor": 2} | 0.962 | 24.0 | 306.6 | 24.3 | | 2,374 / 2,574 |
| lance-ivfrq | W4:label_p01 | hydrated | {"nprobes": 256, "refine_factor": null} | 0.990 | 36.4 | 542.7 | 45.0 | | 3,963 / 4,465 |
| lance-ivfpq-m48 | W1:none | 0.95 | not reached (sweep max 0.937) | | | | | | |
| lance-ivfpq-m48 | W1:none | 0.9 | {"nprobes": 32, "refine_factor": 20} | 0.928 | 19.8 | 273.2 | 3.9 | 333 / 387 | 909 / 1,042 |
| lance-ivfpq-m48 | W2:head_1p | 0.95 | not reached (sweep max 0.937) | | | | | | |
| lance-ivfpq-m48 | W2:head_1p | 0.9 | {"nprobes": 32, "refine_factor": 20} | 0.928 | 15.6 | 278.1 | 4.4 | 481 / 570 | 890 / 1,059 |
| lance-ivfpq-m48 | W2:tail_1p | 0.9, 0.95 | {"nprobes": 128, "refine_factor": 20} | 0.966 | 28.0 | 282.4 | 8.2 | 566 / 852 | 1,964 / 2,352 |
| lance-ivfpq-m48 | W3:label_p50 | 0.9 | {"nprobes": 32, "refine_factor": 20} | 0.918 | 16.3 | 275.6 | 4.0 | 564 / 693 | 1,117 / 1,211 |
| lance-ivfpq-m48 | W3:label_p50 | 0.95 | {"nprobes": 128, "refine_factor": 20} | 0.954 | 30.8 | 467.7 | 6.3 | 1,157 / 1,495 | 2,126 / 2,330 |
| lance-ivfpq-m48 | W3:label_p10 | 0.9 | {"nprobes": 32, "refine_factor": 20} | 0.916 | 15.3 | 275.8 | 4.0 | 549 / 676 | 1,066 / 1,161 |
| lance-ivfpq-m48 | W3:label_p10 | 0.95 | {"nprobes": 64, "refine_factor": 20} | 0.966 | 19.0 | 340.1 | 4.8 | 700 / 805 | 1,455 / 1,557 |
| lance-ivfpq-m48 | W3:label_p1 | 0.9, 0.95 | {"nprobes": 128, "refine_factor": 10} | 0.958 | 26.0 | 374.1 | 5.8 | 913 / 1,211 | 2,189 / 2,398 |
| lance-ivfpq-m48 | W3:label_p01 | 0.9, 0.95 | {"nprobes": 256, "refine_factor": 10} | 0.992 | 40.6 | 622.4 | 9.0 | 1,583 / 1,734 | 3,769 / 4,071 |
| lance-ivfpq-m48 | W4:none | hydrated | {"nprobes": 32, "refine_factor": 20} | 0.928 | 16.8 | 278.6 | 4.1 | | 1,229 / 1,407 |
| lance-ivfpq-m48 | W4:label_p50 | hydrated | {"nprobes": 128, "refine_factor": 20} | 0.954 | 32.2 | 473.1 | 6.5 | | 2,373 / 2,552 |
| lance-ivfpq-m48 | W4:label_p10 | hydrated | {"nprobes": 64, "refine_factor": 20} | 0.966 | 19.4 | 345.6 | 5.0 | | 1,591 / 1,770 |
| lance-ivfpq-m48 | W4:label_p1 | hydrated | {"nprobes": 128, "refine_factor": 10} | 0.958 | 28.9 | 379.4 | 6.0 | | 2,165 / 2,407 |
| lance-ivfpq-m48 | W4:label_p01 | hydrated | {"nprobes": 256, "refine_factor": 10} | 0.992 | 46.9 | 627.8 | 9.1 | | 3,636 / 4,078 |
| lance-hnswsq | W1:none | 0.9 | {"ef": 64, "nprobes": 2} | 0.888 | 13.5 | 26.9 | 33.9 | 253 / 328 | 642 / 696 |
| lance-hnswsq | W1:none | 0.95 | {"ef": 128, "nprobes": 4} | 0.948 | 15.5 | 40.5 | 68.5 | 408 / 578 | 987 / 1,092 |
| lance-hnswsq | W2:head_1p | 0.9 | {"ef": 64, "nprobes": 2} | 0.890 | 10.6 | 31.9 | 34.3 | 167 / 220 | 640 / 729 |
| lance-hnswsq | W2:head_1p | 0.95 | {"ef": 64, "nprobes": 4} | 0.944 | 12.8 | 45.0 | 69.0 | 327 / 487 | 995 / 1,133 |
| lance-hnswsq | W2:tail_1p | 0.9, 0.95 | {"ef": 512, "nprobes": 4} | 0.960 | 13.0 | 45.8 | 68.4 | 493 / 614 | 939 / 1,080 |
| lance-hnswsq | W3:label_p50 | 0.9 | {"ef": 256, "nprobes": 2} | 0.914 | 12.7 | 28.9 | 34.0 | 182 / 232 | 637 / 696 |
| lance-hnswsq | W3:label_p50 | 0.95 | {"ef": 256, "nprobes": 4, "refine_factor": 4} | 0.986 | 15.8 | 81.8 | 68.7 | 467 / 559 | 1,000 / 1,101 |
| lance-hnswsq | W3:label_p10 | 0.9 | {"ef": 128, "nprobes": 2} | 0.900 | 12.8 | 28.8 | 34.0 | 427 / 524 | 775 / 898 |
| lance-hnswsq | W3:label_p10 | 0.95 | {"ef": 256, "nprobes": 4} | 0.964 | 14.8 | 42.3 | 68.6 | 661 / 918 | 1,019 / 1,206 |
| lance-hnswsq | W3:label_p1 | 0.9, 0.95 | {"ef": 128, "nprobes": 4} | 0.960 | 14.4 | 41.6 | 68.6 | 345 / 417 | 891 / 953 |
| lance-hnswsq | W3:label_p01 | 0.9, 0.95 | {"ef": 512, "nprobes": 4} | 0.960 | 14.7 | 41.9 | 68.6 | 321 / 416 | 954 / 1,106 |
| lance-hnswsq | W4:none | hydrated | {"ef": 128, "nprobes": 4} | 0.948 | 15.8 | 45.2 | 68.7 | | 965 / 1,048 |
| lance-hnswsq | W4:label_p50 | hydrated | {"ef": 256, "nprobes": 4, "refine_factor": 4} | 0.986 | 15.7 | 87.4 | 68.9 | | 1,057 / 1,250 |
| lance-hnswsq | W4:label_p10 | hydrated | {"ef": 256, "nprobes": 4} | 0.964 | 14.8 | 47.4 | 68.8 | | 1,027 / 1,249 |
| lance-hnswsq | W4:label_p1 | hydrated | {"ef": 128, "nprobes": 4} | 0.960 | 14.7 | 47.7 | 68.8 | | 1,094 / 1,261 |
| lance-hnswsq | W4:label_p01 | hydrated | {"ef": 512, "nprobes": 4} | 0.960 | 14.7 | 47.7 | 68.8 | | 1,099 / 1,387 |
| parquet | W1:none | 0.9, 0.95 | exact scan | 1.000 | 3.4 | 143.0 | 284.1 | 1,373 / 1,605 | 1,208 / 1,331 |
| parquet | W2:head_1p | 0.9, 0.95 | exact scan | 1.000 | 4.5 | 23.0 | 291.1 | 1,124 / 1,676 | 1,834 / 2,235 |
| parquet | W2:tail_1p | 0.9, 0.95 | exact scan | 1.000 | 5.0 | 5.0 | 6.1 | 194 / 222 | 385 / 511 |
| parquet | W3:label_p50 | 0.9, 0.95 | exact scan | 1.000 | 6.0 | 37.0 | 291.1 | 1,301 / 1,638 | 1,843 / 1,962 |
| parquet | W3:label_p10 | 0.9, 0.95 | exact scan | 1.000 | 6.5 | 37.0 | 291.1 | 1,768 / 2,080 | 2,521 / 2,907 |
| parquet | W3:label_p1 | 0.9, 0.95 | exact scan | 1.000 | 6.0 | 37.0 | 291.1 | 1,360 / 1,794 | 1,768 / 2,151 |
| parquet | W3:label_p01 | 0.9, 0.95 | exact scan | 1.000 | 6.1 | 37.0 | 291.1 | 1,349 / 1,975 | 2,102 / 2,445 |
| parquet | W4:none | hydrated | exact scan | 1.000 | 3.4 | 143.0 | 284.1 | | 1,532 / 1,854 |
| parquet | W4:label_p50 | hydrated | exact scan | 1.000 | 6.0 | 44.0 | 291.1 | | 1,844 / 2,307 |
| parquet | W4:label_p10 | hydrated | exact scan | 1.000 | 5.8 | 44.0 | 291.1 | | 1,830 / 2,068 |
| parquet | W4:label_p1 | hydrated | exact scan | 1.000 | 6.0 | 44.0 | 291.1 | | 1,828 / 1,908 |
| parquet | W4:label_p01 | hydrated | exact scan | 1.000 | 5.8 | 44.0 | 291.1 | | 1,833 / 1,941 |
| lance-ivfpq-m96 | W1:none | 0.9 | {"nprobes": 16, "refine_factor": 5} | 0.906 | 16.3 | 100.0 | 3.1 | 240 / 352 | 677 / 733 |
| lance-ivfpq-m96 | W1:none | 0.95 | {"nprobes": 32, "refine_factor": 10} | 0.964 | 19.5 | 180.5 | 3.9 | 357 / 436 | 834 / 926 |
| lance-ivfpq-m96 | W2:head_1p | 0.9 | {"nprobes": 16, "refine_factor": 10} | 0.918 | 12.6 | 153.3 | 3.8 | 414 / 523 | 862 / 987 |
| lance-ivfpq-m96 | W2:head_1p | 0.95 | {"nprobes": 32, "refine_factor": 10} | 0.964 | 15.9 | 185.5 | 4.4 | 531 / 741 | 989 / 1,095 |
| lance-ivfpq-m96 | W2:tail_1p | 0.9, 0.95 | {"nprobes": 128, "refine_factor": 5} | 0.960 | 29.6 | 297.5 | 8.4 | 628 / 856 | 2,025 / 2,392 |
| lance-ivfpq-m96 | W3:label_p50 | 0.9 | {"nprobes": 32, "refine_factor": 10} | 0.934 | 17.4 | 182.6 | 4.0 | 244 / 300 | 883 / 981 |
| lance-ivfpq-m96 | W3:label_p50 | 0.95 | {"nprobes": 64, "refine_factor": 5} | 0.962 | 21.6 | 198.3 | 5.1 | 400 / 526 | 1,233 / 1,355 |
| lance-ivfpq-m96 | W3:label_p10 | 0.9 | {"nprobes": 32, "refine_factor": 5} | 0.928 | 17.8 | 134.0 | 3.8 | 253 / 319 | 816 / 902 |
| lance-ivfpq-m96 | W3:label_p10 | 0.95 | {"nprobes": 64, "refine_factor": 5} | 0.968 | 22.9 | 198.3 | 5.1 | 427 / 526 | 1,123 / 1,272 |
| lance-ivfpq-m96 | W3:label_p1 | 0.9 | {"nprobes": 64, "refine_factor": 5} | 0.904 | 23.0 | 198.3 | 5.1 | 242 / 272 | 1,064 / 1,183 |
| lance-ivfpq-m96 | W3:label_p1 | 0.95 | {"nprobes": 128, "refine_factor": 10} | 0.982 | 34.0 | 374.7 | 7.9 | 478 / 629 | 1,721 / 1,840 |
| lance-ivfpq-m96 | W3:label_p01 | 0.9, 0.95 | {"nprobes": 256, "refine_factor": 20} | 0.978 | 49.7 | 620.7 | 13.0 | 1,033 / 1,198 | 3,485 / 3,765 |
| lance-ivfpq-m96 | W4:none | hydrated | {"nprobes": 32, "refine_factor": 10} | 0.964 | 18.4 | 185.9 | 4.1 | | 939 / 1,024 |
| lance-ivfpq-m96 | W4:label_p50 | hydrated | {"nprobes": 64, "refine_factor": 5} | 0.962 | 24.0 | 203.6 | 5.3 | | 1,245 / 1,364 |
| lance-ivfpq-m96 | W4:label_p10 | hydrated | {"nprobes": 64, "refine_factor": 5} | 0.968 | 23.8 | 203.7 | 5.3 | | 1,219 / 1,322 |
| lance-ivfpq-m96 | W4:label_p1 | hydrated | {"nprobes": 128, "refine_factor": 10} | 0.982 | 31.3 | 380.0 | 8.1 | | 2,001 / 2,282 |
| lance-ivfpq-m96 | W4:label_p01 | hydrated | {"nprobes": 256, "refine_factor": 20} | 0.978 | 46.3 | 626.2 | 13.2 | | 3,520 / 3,800 |
| iceberg | W1:none | 0.9, 0.95 | exact scan | 1.000 | 9.0 | 17.0 | 292.8 | 4,769 / 9,567 | 5,843 / 8,953 |
| iceberg | W2:head_1p | 0.9, 0.95 | exact scan | 1.000 | 9.0 | 17.0 | 292.8 | 6,660 / 11,429 | 7,471 / 13,658 |
| iceberg | W2:tail_1p | 0.9, 0.95 | exact scan | 1.000 | 9.0 | 5.0 | 6.1 | 108 / 158 | 351 / 423 |
| iceberg | W3:label_p50 | 0.9, 0.95 | exact scan | 1.000 | 9.0 | 23.0 | 292.9 | 5,024 / 7,290 | 2,662 / 7,369 |
| iceberg | W3:label_p10 | 0.9, 0.95 | exact scan | 1.000 | 9.0 | 23.0 | 292.9 | 1,152 / 1,580 | 1,521 / 2,089 |
| iceberg | W3:label_p1 | 0.9, 0.95 | exact scan | 1.000 | 9.0 | 23.0 | 292.9 | 980 / 1,716 | 1,584 / 2,267 |
| iceberg | W3:label_p01 | 0.9, 0.95 | exact scan | 1.000 | 9.0 | 23.0 | 292.9 | 1,116 / 2,112 | 1,548 / 2,341 |
| iceberg | W4:none | hydrated | exact scan | 1.000 | 16.0 | 26.6 | 293.3 | | 8,280 / 11,714 |
| iceberg | W4:label_p50 | hydrated | exact scan | 1.000 | 16.0 | 32.9 | 293.4 | | 1,873 / 2,731 |
| iceberg | W4:label_p10 | hydrated | exact scan | 1.000 | 16.0 | 32.8 | 293.4 | | 1,454 / 1,686 |
| iceberg | W4:label_p1 | hydrated | exact scan | 1.000 | 16.0 | 32.8 | 293.3 | | 1,243 / 1,303 |
| iceberg | W4:label_p01 | hydrated | exact scan | 1.000 | 16.0 | 33.4 | 293.3 | | 1,226 / 1,350 |
| vortex | W1:none | 0.9, 0.95 | exact scan | 1.000 | 4.2 | 21.0 | 271.7 | 863 / 981 | 1,060 / 1,348 |
| vortex | W2:head_1p | 0.9, 0.95 | exact scan | 1.000 | 5.5 | 23.6 | 269.8 | 835 / 885 | 1,216 / 1,330 |
| vortex | W2:tail_1p | 0.9, 0.95 | exact scan | 1.000 | 5.0 | 5.0 | 3.3 | 43 / 47 | 169 / 175 |
| vortex | W3:label_p50 | 0.9, 0.95 | exact scan | 1.000 | 6.5 | 24.0 | 271.8 | 675 / 857 | 1,004 / 1,117 |
| vortex | W3:label_p10 | 0.9, 0.95 | exact scan | 1.000 | 6.5 | 24.9 | 271.8 | 470 / 613 | 880 / 944 |
| vortex | W3:label_p1 | 0.9, 0.95 | exact scan | 1.000 | 6.5 | 24.6 | 271.7 | 442 / 471 | 838 / 878 |
| vortex | W3:label_p01 | 0.9, 0.95 | exact scan | 1.000 | 6.6 | 33.7 | 157.8 | 272 / 304 | 766 / 789 |
| vortex | W4:none | hydrated | exact scan | 1.000 | 7.3 | 24.0 | 272.3 | | 1,059 / 1,142 |
| vortex | W4:label_p50 | hydrated | exact scan | 1.000 | 9.6 | 28.0 | 272.4 | | 1,073 / 1,142 |
| vortex | W4:label_p10 | hydrated | exact scan | 1.000 | 9.4 | 27.9 | 272.4 | | 945 / 999 |
| vortex | W4:label_p1 | hydrated | exact scan | 1.000 | 9.7 | 28.1 | 272.3 | | 931 / 962 |
| vortex | W4:label_p01 | hydrated | exact scan | 1.000 | 9.3 | 38.0 | 155.9 | | 850 / 875 |
| arrow-ipc | W1:none | 0.9, 0.95 | exact scan | 1.000 | 11.0 | 28.0 | 308.0 | 689 / 856 | 1,048 / 1,085 |
| arrow-ipc | W2:head_1p | 0.9, 0.95 | exact scan | 1.000 | 11.0 | 28.0 | 308.0 | 691 / 2,090 | 1,080 / 1,611 |
| arrow-ipc | W2:tail_1p | 0.9, 0.95 | exact scan | 1.000 | 11.0 | 28.0 | 308.0 | 507 / 551 | 869 / 906 |
| arrow-ipc | W3:label_p50 | 0.9, 0.95 | exact scan | 1.000 | 11.0 | 34.0 | 308.8 | 635 / 748 | 1,021 / 1,141 |
| arrow-ipc | W3:label_p10 | 0.9, 0.95 | exact scan | 1.000 | 11.0 | 34.0 | 308.8 | 504 / 599 | 912 / 990 |
| arrow-ipc | W3:label_p1 | 0.9, 0.95 | exact scan | 1.000 | 11.0 | 34.0 | 308.8 | 517 / 603 | 901 / 950 |
| arrow-ipc | W3:label_p01 | 0.9, 0.95 | exact scan | 1.000 | 11.0 | 34.0 | 308.8 | 513 / 597 | 909 / 951 |
| arrow-ipc | W4:none | hydrated | exact scan | 1.000 | 17.0 | 53.0 | 310.1 | | 1,248 / 1,299 |
| arrow-ipc | W4:label_p50 | hydrated | exact scan | 1.000 | 17.0 | 59.0 | 310.9 | | 1,205 / 1,277 |
| arrow-ipc | W4:label_p10 | hydrated | exact scan | 1.000 | 17.0 | 59.0 | 310.9 | | 1,122 / 1,162 |
| arrow-ipc | W4:label_p1 | hydrated | exact scan | 1.000 | 17.1 | 59.0 | 310.9 | | 1,086 / 1,122 |
| arrow-ipc | W4:label_p01 | hydrated | exact scan | 1.000 | 17.0 | 59.0 | 310.9 | | 1,102 / 1,141 |
| lance-scan | W1:none | 0.9, 0.95 | exact scan | 1.000 | 6.0 | 24.1 | 307.4 | 1,140 / 1,501 | 1,684 / 1,983 |
| lance-scan | W2:head_1p | 0.9, 0.95 | exact scan | 1.000 | 10.0 | 29.1 | 304.8 | 1,598 / 1,822 | 1,667 / 1,847 |
| lance-scan | W2:tail_1p | 0.9, 0.95 | exact scan | 1.000 | 10.0 | 12.0 | 3.2 | 68 / 77 | 314 / 330 |
| lance-scan | W3:label_p50 | 0.9, 0.95 | exact scan | 1.000 | 8.0 | 26.2 | 307.5 | 1,003 / 1,245 | 1,171 / 1,366 |
| lance-scan | W3:label_p10 | 0.9, 0.95 | exact scan | 1.000 | 8.0 | 973.0 | 216.0 | 1,342 / 1,726 | 1,410 / 1,565 |
| lance-scan | W3:label_p1 | 0.9, 0.95 | exact scan | 1.000 | 8.0 | 806.3 | 8.8 | 696 / 765 | 911 / 1,039 |
| lance-scan | W3:label_p01 | 0.9, 0.95 | exact scan | 1.000 | 8.0 | 114.3 | 0.8 | 122 / 163 | 307 / 346 |
| lance-scan | W4:none | hydrated | exact scan | 1.000 | 6.0 | 29.3 | 307.6 | | 1,106 / 1,250 |
| lance-scan | W4:label_p50 | hydrated | exact scan | 1.000 | 8.0 | 31.6 | 307.7 | | 964 / 1,035 |
| lance-scan | W4:label_p10 | hydrated | exact scan | 1.000 | 8.0 | 978.5 | 216.2 | | 1,491 / 1,629 |
| lance-scan | W4:label_p1 | hydrated | exact scan | 1.000 | 8.0 | 811.3 | 9.0 | | 999 / 1,187 |
| lance-scan | W4:label_p01 | hydrated | exact scan | 1.000 | 8.0 | 119.7 | 1.0 | | 317 / 395 |
| mvs | W1:none | 0.9 | {"budget": 1600000, "rerank": 64} | 0.938 | 5.0 | 77.4 | 2.1 | 166 / 195 | 249 / 291 |
| mvs | W1:none | 0.95 | {"budget": 1600000, "rerank": 128} | 0.962 | 5.0 | 130.7 | 2.2 | 151 / 178 | 361 / 459 |
| mvs | W2:head_1p | 0.9 | {"budget": 800000, "rerank": 64} | 0.918 | 5.0 | 73.9 | 1.2 | 164 / 221 | 259 / 304 |
| mvs | W2:head_1p | 0.95 | {"budget": 3200000, "rerank": 64} | 0.956 | 5.0 | 90.8 | 3.8 | 139 / 185 | 252 / 321 |
| mvs | W2:tail_1p | 0.9, 0.95 | {"budget": 400000, "rerank": 64} | 0.974 | 5.0 | 54.1 | 0.6 | 125 / 151 | 243 / 303 |
| mvs | W3:label_p50 | 0.9 | {"budget": 800000, "rerank": 64} | 0.884 | 5.0 | 75.4 | 1.6 | 101 / 138 | 237 / 287 |
| mvs | W3:label_p50 | 0.95 | {"budget": 3200000, "rerank": 128} | 0.968 | 5.0 | 148.2 | 4.3 | 183 / 305 | 268 / 318 |
| mvs | W3:label_p10 | 0.9, 0.95 | {"budget": 1600000, "rerank": 64} | 0.952 | 5.0 | 70.3 | 1.7 | 91 / 114 | 211 / 238 |
| mvs | W3:label_p1 | 0.9, 0.95 | {"budget": 400000, "rerank": 64} | 0.982 | 5.0 | 71.9 | 0.5 | 97 / 127 | 203 / 226 |
| mvs | W3:label_p01 | 0.9, 0.95 | {"budget": 400000, "rerank": 64} | 1.000 | 5.0 | 72.0 | 0.3 | 98 / 165 | 194 / 214 |
| mvs | W4:none | hydrated | {"budget": 1600000, "rerank": 128} | 0.962 | 6.0 | 140.7 | 2.4 | | 279 / 327 |
| mvs | W4:label_p50 | hydrated | {"budget": 3200000, "rerank": 128} | 0.968 | 6.0 | 158.1 | 4.5 | | 307 / 415 |
| mvs | W4:label_p10 | hydrated | {"budget": 1600000, "rerank": 64} | 0.952 | 6.0 | 80.3 | 1.9 | | 257 / 304 |
| mvs | W4:label_p1 | hydrated | {"budget": 400000, "rerank": 64} | 0.982 | 6.1 | 81.7 | 0.7 | | 247 / 290 |
| mvs | W4:label_p01 | hydrated | {"budget": 400000, "rerank": 64} | 1.000 | 6.0 | 81.0 | 0.5 | | 247 / 297 |
| mvs-pinned | W1:none | 0.9 | {"budget": 800000, "rerank": 64} | 0.916 | 3.0 | 67.9 | 1.2 | 79 / 145 | 164 / 183 |
| mvs-pinned | W1:none | 0.95 | {"budget": 3200000, "rerank": 64} | 0.956 | 3.0 | 84.9 | 3.8 | 98 / 118 | 191 / 245 |
| mvs-pinned | W2:head_1p | 0.9, 0.95 | {"budget": 3200000, "rerank": 64} | 0.956 | 3.0 | 87.8 | 3.8 | 106 / 171 | 218 / 265 |
| mvs-pinned | W2:tail_1p | 0.9, 0.95 | {"budget": 400000, "rerank": 64} | 0.974 | 3.0 | 51.1 | 0.6 | 62 / 81 | 143 / 170 |
| mvs-pinned | W3:label_p50 | 0.9 | {"budget": 800000, "rerank": 64} | 0.884 | 3.0 | 72.4 | 1.6 | 140 / 212 | 175 / 217 |
| mvs-pinned | W3:label_p50 | 0.95 | {"budget": 3200000, "rerank": 128} | 0.968 | 3.0 | 145.2 | 4.3 | 205 / 267 | 233 / 307 |
| mvs-pinned | W3:label_p10 | 0.9, 0.95 | {"budget": 1600000, "rerank": 64} | 0.952 | 3.0 | 67.3 | 1.7 | 125 / 154 | 191 / 264 |
| mvs-pinned | W3:label_p1 | 0.9, 0.95 | {"budget": 400000, "rerank": 64} | 0.982 | 3.0 | 68.9 | 0.5 | 98 / 119 | 168 / 190 |
| mvs-pinned | W3:label_p01 | 0.9, 0.95 | {"budget": 400000, "rerank": 64} | 1.000 | 3.0 | 69.0 | 0.3 | 98 / 149 | 163 / 207 |
| mvs-pinned | W4:none | hydrated | {"budget": 3200000, "rerank": 64} | 0.956 | 4.0 | 94.7 | 4.0 | | 194 / 228 |
| mvs-pinned | W4:label_p50 | hydrated | {"budget": 3200000, "rerank": 128} | 0.968 | 4.0 | 155.1 | 4.5 | | 250 / 361 |
| mvs-pinned | W4:label_p10 | hydrated | {"budget": 1600000, "rerank": 64} | 0.952 | 4.0 | 77.3 | 1.9 | | 238 / 291 |
| mvs-pinned | W4:label_p1 | hydrated | {"budget": 400000, "rerank": 64} | 0.982 | 4.0 | 78.7 | 0.7 | | 264 / 326 |
| mvs-pinned | W4:label_p01 | hydrated | {"budget": 400000, "rerank": 64} | 1.000 | 4.0 | 78.0 | 0.5 | | 226 / 302 |
| mvs-rq4 | W1:none | 0.9 | {"budget": 2400000, "rerank": 16} | 0.924 | 5.0 | 29.7 | 2.7 | 114 / 179 | 246 / 279 |
| mvs-rq4 | W1:none | 0.95 | {"budget": 2400000, "rerank": 48} | 0.948 | 5.0 | 58.3 | 2.8 | 164 / 218 | 254 / 296 |
| mvs-rq4 | W2:head_1p | 0.9 | {"budget": 2400000, "rerank": 16} | 0.924 | 5.0 | 32.8 | 2.8 | 91 / 124 | 204 / 229 |
| mvs-rq4 | W2:head_1p | 0.95 | {"budget": 2400000, "rerank": 32} | 0.948 | 5.0 | 47.3 | 2.8 | 106 / 139 | 204 / 240 |
| mvs-rq4 | W2:tail_1p | 0.9, 0.95 | {"budget": 1200000, "rerank": 16} | 0.984 | 5.0 | 21.3 | 1.0 | 58 / 76 | 179 / 190 |
| mvs-rq4 | W3:label_p50 | 0.9 | {"budget": 2400000, "rerank": 32} | 0.916 | 5.0 | 47.6 | 3.2 | 116 / 135 | 224 / 250 |
| mvs-rq4 | W3:label_p50 | 0.95 | {"budget": 4800000, "rerank": 32} | 0.950 | 5.0 | 54.8 | 5.6 | 150 / 174 | 256 / 282 |
| mvs-rq4 | W3:label_p10 | 0.9, 0.95 | {"budget": 4800000, "rerank": 16} | 0.964 | 5.0 | 23.8 | 4.3 | 85 / 102 | 229 / 244 |
| mvs-rq4 | W3:label_p1 | 0.9, 0.95 | {"budget": 1200000, "rerank": 16} | 0.986 | 5.0 | 24.0 | 0.6 | 62 / 82 | 183 / 200 |
| mvs-rq4 | W3:label_p01 | 0.9, 0.95 | {"budget": 1200000, "rerank": 16} | 1.000 | 5.0 | 24.0 | 0.3 | 52 / 80 | 164 / 188 |
| mvs-rq4 | W4:none | hydrated | {"budget": 2400000, "rerank": 48} | 0.948 | 6.0 | 68.3 | 3.0 | | 274 / 313 |
| mvs-rq4 | W4:label_p50 | hydrated | {"budget": 4800000, "rerank": 32} | 0.950 | 6.0 | 64.7 | 5.8 | | 333 / 379 |
| mvs-rq4 | W4:label_p10 | hydrated | {"budget": 4800000, "rerank": 16} | 0.964 | 6.0 | 33.7 | 4.5 | | 308 / 349 |
| mvs-rq4 | W4:label_p1 | hydrated | {"budget": 1200000, "rerank": 16} | 0.986 | 6.0 | 33.8 | 0.9 | | 237 / 265 |
| mvs-rq4 | W4:label_p01 | hydrated | {"budget": 1200000, "rerank": 16} | 1.000 | 6.0 | 33.0 | 0.5 | | 228 / 247 |
| mvs-rq4-pinned | W1:none | 0.9 | {"budget": 2400000, "rerank": 16} | 0.924 | 3.0 | 26.7 | 2.7 | 57 / 73 | 147 / 171 |
| mvs-rq4-pinned | W1:none | 0.95 | {"budget": 2400000, "rerank": 32} | 0.948 | 3.0 | 41.3 | 2.8 | 104 / 129 | 178 / 219 |
| mvs-rq4-pinned | W2:head_1p | 0.9, 0.95 | {"budget": 2400000, "rerank": 32} | 0.948 | 3.0 | 44.3 | 2.8 | 106 / 212 | 154 / 194 |
| mvs-rq4-pinned | W2:tail_1p | 0.9, 0.95 | {"budget": 1200000, "rerank": 16} | 0.984 | 3.0 | 18.3 | 1.0 | 44 / 60 | 116 / 128 |
| mvs-rq4-pinned | W3:label_p50 | 0.9 | {"budget": 2400000, "rerank": 32} | 0.916 | 3.0 | 44.6 | 3.2 | 74 / 92 | 141 / 175 |
| mvs-rq4-pinned | W3:label_p50 | 0.95 | {"budget": 4800000, "rerank": 24} | 0.946 | 3.0 | 44.5 | 5.6 | 79 / 109 | 140 / 157 |
| mvs-rq4-pinned | W3:label_p10 | 0.9, 0.95 | {"budget": 4800000, "rerank": 16} | 0.964 | 3.0 | 20.8 | 4.3 | 75 / 94 | 168 / 179 |
| mvs-rq4-pinned | W3:label_p1 | 0.9, 0.95 | {"budget": 1200000, "rerank": 16} | 0.986 | 3.0 | 21.0 | 0.6 | 39 / 51 | 109 / 120 |
| mvs-rq4-pinned | W3:label_p01 | 0.9, 0.95 | {"budget": 1200000, "rerank": 16} | 1.000 | 3.0 | 21.0 | 0.3 | 41 / 63 | 100 / 107 |
| mvs-rq4-pinned | W4:none | hydrated | {"budget": 2400000, "rerank": 32} | 0.948 | 4.0 | 51.3 | 3.0 | | 164 / 195 |
| mvs-rq4-pinned | W4:label_p50 | hydrated | {"budget": 4800000, "rerank": 24} | 0.946 | 4.0 | 54.4 | 5.8 | | 182 / 210 |
| mvs-rq4-pinned | W4:label_p10 | hydrated | {"budget": 4800000, "rerank": 16} | 0.964 | 4.0 | 30.7 | 4.5 | | 192 / 222 |
| mvs-rq4-pinned | W4:label_p1 | hydrated | {"budget": 1200000, "rerank": 16} | 0.986 | 4.0 | 30.8 | 0.9 | | 161 / 188 |
| mvs-rq4-pinned | W4:label_p01 | hydrated | {"budget": 1200000, "rerank": 16} | 1.000 | 4.0 | 30.0 | 0.5 | | 142 / 168 |

| format | storage MB | build s | build peak RSS MB | build PUTs | W5 commit p50 ms | PUTs / commit | KB / commit | commit round trips | freshness recall@10 | W5 query p50 ms | W5 query GETs |
|---|---|---|---|---|---|---|---|---|---|---|---|
| lance-ivfrq | 359.9 | 36.9 | 1,560.8 | 81 | 369 | 3.0 | 312.5 | 6.0 | 0.980 | 1,157 | 149.4 |
| lance-ivfpq-m48 | 315.5 | 81.3 | 1,641.1 | 73 | 256 | 3.0 | 312.6 | 6.0 | 0.953 | 930 | 286.8 |
| lance-hnswsq | 404.1 | 84.5 | 1,705.5 | 89 | 331 | 3.0 | 312.6 | 6.0 | 0.994 | 1,068 | 63.4 |
| parquet | 283.9 | 18.1 | 1,546.3 | 13 | 155 | 1.0 | 286.1 | 1.0 | 1.000 | 1,609 | 154.0 |
| lance-ivfpq-m96 | 320.3 | 92.2 | 1,837.2 | 74 | 275 | 3.0 | 312.6 | 6.0 | 0.976 | 958 | 193.8 |
| iceberg | 293.0 | 13.5 | 1,333.9 | 32 | 913 | 4.0 | 464.6 | 19.1 | 1.000 | 2,773 | 33.5 |
| vortex | 272.1 | 4.0 | 1,449.2 | 17 | 130 | 1.0 | 274.9 | 3.0 | 1.000 | 1,158 | 32.1 |
| arrow-ipc | 310.1 | 1.1 | 2,116.1 | 30 | 129 | 1.0 | 311.6 | 3.0 | 1.000 | 1,083 | 61.0 |
| lance-scan | 308.7 | 16.6 | 994.2 | 68 | 220 | 3.0 | 312.2 | 6.0 | 1.000 | 1,127 | 37.3 |
| mvs | 235.4 | 15.3 | 1,470.7 | 62 | 142 | 1.0 | 288.6 | 4.0 | 0.974 | 259 | 135.5 |
| mvs-pinned | 235.4 | 16.0 | 1,616.2 | 62 | 136 | 1.0 | 288.6 | 4.0 | 0.973 | 166 | 90.1 |
| mvs-rq4 | 251.9 | 32.7 | 1,310.5 | 62 | 164 | 1.0 | 288.6 | 4.0 | 0.954 | 274 | 63.7 |
| mvs-rq4-pinned | 251.9 | 21.4 | 1,320.8 | 62 | 150 | 1.0 | 288.6 | 4.0 | 0.954 | 207 | 46.8 |

# Baseline (commit f6019a2 ranking, 161 cases; dev = even index, test = odd index)

    all
    cases=161 positive=146 negative=15
    Recall@1=0.527 Recall@3=0.651 Recall@5=0.671 MRR=0.589
    false_hit_rate=0.000 (0/15)
      cli      n=  6 R@1=0.67 R@3=0.67 MRR=0.67
      concept  n=  8 R@1=0.50 R@3=0.62 MRR=0.56
      nl_en    n= 74 R@1=0.43 R@3=0.58 MRR=0.51
      symbol   n= 49 R@1=0.76 R@3=0.88 MRR=0.81
      zh       n=  9 R@1=0.00 R@3=0.00 MRR=0.00
    == dev
    cases=81 positive=73 negative=8
    Recall@1=0.493 Recall@3=0.630 Recall@5=0.644 MRR=0.561
    false_hit_rate=0.000 (0/8)
    == test
    cases=80 positive=73 negative=7
    Recall@1=0.562 Recall@3=0.671 Recall@5=0.699 MRR=0.617
    false_hit_rate=0.000 (0/7)

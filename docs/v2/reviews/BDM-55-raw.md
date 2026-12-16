# BDM-55 · 合成测试原始证据

列定义及运行环境见 [BDM-55](BDM-55.md)。每组保留独立测试程序 stdout / stderr 及进程测量；`raw_ns` 为时间顺序的暖查询或轮询耗时，单位纳秒。

## 1000

```text
running 1 test
BDM_BENCH {"case":"all","first_ns":519564,"path":"BdmApp.filtered_media","raw_ns":[283728,265521,260072,286171,257889,325191,249556,285802,289917,239161,344119,253633,258220,257038,274294,297900,318480,283999,283608,286462],"rows":1000,"seed":17,"warm":{"mean_ns":280038,"n":20,"p50_ns":283608,"p95_ns":325191,"peak_ns":344119}}
BDM_BENCH {"case":"common","first_ns":268656,"path":"BdmApp.filtered_media","raw_ns":[265450,240834,286422,262095,246172,261885,227123,241374,244348,248074,217508,214253,215414,216767,225420,239121,248725,273283,262225,245941],"rows":1000,"seed":17,"warm":{"mean_ns":244121,"n":20,"p50_ns":244348,"p95_ns":273283,"peak_ns":286422}}
BDM_BENCH {"case":"rare","first_ns":89034,"path":"BdmApp.filtered_media","raw_ns":[78499,75243,88564,72119,70336,92229,72640,90136,74041,82605,81003,68404,84978,68533,83476,83957,72750,96636,73380,89705],"rows":1000,"seed":17,"warm":{"mean_ns":79961,"n":20,"p50_ns":78499,"p95_ns":92229,"peak_ns":96636}}
BDM_BENCH {"case":"combined","first_ns":300022,"path":"BdmApp.filtered_media","raw_ns":[306993,344630,317359,286802,257990,311810,266352,272771,290237,265230,240803,240322,247073,245220,280743,268485,304079,320083,283768,266612],"rows":1000,"seed":17,"warm":{"mean_ns":280868,"n":20,"p50_ns":272771,"p95_ns":320083,"peak_ns":344630}}
BDM_BENCH {"case":"absent","first_ns":69405,"path":"BdmApp.filtered_media","raw_ns":[68424,67251,68103,66340,67562,68944,92669,69715,66019,63246,63365,62734,64277,61884,67161,66851,124748,74513,72129,67782],"rows":1000,"seed":17,"warm":{"mean_ns":71185,"n":20,"p50_ns":67251,"p95_ns":92669,"peak_ns":124748}}
test desktop_bench::desktop_filter_latency ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 130 filtered out; finished in 0.03s


MEASUREMENT 1000 0 0.034 57088
```

## 10000

```text
running 1 test
BDM_BENCH {"case":"all","first_ns":3787063,"path":"BdmApp.filtered_media","raw_ns":[2388634,1690620,1655778,1654956,1651301,1665502,1736951,2020488,1836981,1956542,1870602,2207199,2134631,1822799,2125696,2028670,2619201,3173908,3009871,3144173],"rows":10000,"seed":17,"warm":{"mean_ns":2119725,"n":20,"p50_ns":1956542,"p95_ns":3144173,"peak_ns":3173908}}
BDM_BENCH {"case":"common","first_ns":2415273,"path":"BdmApp.filtered_media","raw_ns":[1979135,1589818,1590159,1726625,1626283,1626223,1624320,1804232,1742659,1677210,1645572,1806255,1828639,1756831,1707266,1625532,2461324,2787015,2714164,2721025],"rows":10000,"seed":17,"warm":{"mean_ns":1902014,"n":20,"p50_ns":1726625,"p95_ns":2721025,"peak_ns":2787015}}
BDM_BENCH {"case":"rare","first_ns":503971,"path":"BdmApp.filtered_media","raw_ns":[498592,504010,476038,492864,544711,477059,475387,578923,494947,476148,475968,536620,545143,476018,495167,501527,495157,766596,792796,794319],"rows":10000,"seed":17,"warm":{"mean_ns":544899,"n":20,"p50_ns":495167,"p95_ns":792796,"peak_ns":794319}}
BDM_BENCH {"case":"combined","first_ns":2074319,"path":"BdmApp.filtered_media","raw_ns":[1879545,1788118,1772244,1753596,1786935,1769219,1747847,1804682,1745313,1769049,1746464,1875760,1896762,1751623,1747226,1872574,2490957,2790189,3002199,2910700],"rows":10000,"seed":17,"warm":{"mean_ns":1995050,"n":20,"p50_ns":1786935,"p95_ns":2910700,"peak_ns":3002199}}
BDM_BENCH {"case":"absent","first_ns":593065,"path":"BdmApp.filtered_media","raw_ns":[813427,463830,459844,457209,487696,446223,442958,444681,472603,462277,477911,487906,462968,516279,549079,464120,639315,664392,767979,713947],"rows":10000,"seed":17,"warm":{"mean_ns":534732,"n":20,"p50_ns":472603,"p95_ns":767979,"peak_ns":813427}}
test desktop_bench::desktop_filter_latency ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 130 filtered out; finished in 0.22s


MEASUREMENT 10000 0 0.2196 57088
```

## 50000

```text
running 1 test
BDM_BENCH {"case":"all","first_ns":14371080,"path":"BdmApp.filtered_media","raw_ns":[17567371,16116232,14805504,8704321,14584651,8993056,9634014,8810651,8613043,8687275,9159907,9447492,9427061,9188471,10862547,15459551,14198990,9464017,9279578,9794105],"rows":50000,"seed":17,"warm":{"mean_ns":11139891,"n":20,"p50_ns":9447492,"p95_ns":16116232,"peak_ns":17567371}}
BDM_BENCH {"case":"common","first_ns":10609435,"path":"BdmApp.filtered_media","raw_ns":[15179709,13469088,11112674,16094509,13601097,12936355,8092669,7961300,8100580,8113169,8595998,9163973,8781357,8607185,14636439,14395597,9311587,9038145,9582085,9178706],"rows":50000,"seed":17,"warm":{"mean_ns":10797611,"n":20,"p50_ns":9178706,"p95_ns":15179709,"peak_ns":16094509}}
BDM_BENCH {"case":"rare","first_ns":4201393,"path":"BdmApp.filtered_media","raw_ns":[4372355,4802264,2451058,4143000,4100306,2448343,2445630,2432760,2715406,3370515,2402634,2630749,2624920,2633673,4108939,4507830,4439226,2640583,2595556,4345285],"rows":50000,"seed":17,"warm":{"mean_ns":3310551,"n":20,"p50_ns":2640583,"p95_ns":4507830,"peak_ns":4802264}}
BDM_BENCH {"case":"combined","first_ns":15812153,"path":"BdmApp.filtered_media","raw_ns":[14912536,15571761,14325010,16177444,16871761,8982150,9770659,9101871,9489135,57734179,9526350,9796078,9486982,9804530,14930042,14983944,15051856,9744540,8970041,15173570],"rows":50000,"seed":17,"warm":{"mean_ns":14520221,"n":20,"p50_ns":9804530,"p95_ns":16871761,"peak_ns":57734179}}
BDM_BENCH {"case":"absent","first_ns":4443263,"path":"BdmApp.filtered_media","raw_ns":[3961156,4193487,3729345,2354091,3959343,2291747,2576086,2324837,2287221,2797089,2417547,2294942,2277496,2973556,4102799,4052904,4048197,2718391,2771261,4190101],"rows":50000,"seed":17,"warm":{"mean_ns":3116079,"n":20,"p50_ns":2771261,"p95_ns":4190101,"peak_ns":4193487}}
test desktop_bench::desktop_filter_latency ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 130 filtered out; finished in 1.25s


MEASUREMENT 50000 0 1.2555 57088
```

## 100000

```text
running 1 test
BDM_BENCH {"case":"all","first_ns":50405809,"path":"BdmApp.filtered_media","raw_ns":[23379559,24060537,25113760,23646913,26202989,31592338,18894083,18852239,31692529,17785049,174245716,18555461,18283491,18670545,19654800,17187948,18415560,18114587,18171182,24552128],"rows":100000,"seed":17,"warm":{"mean_ns":29353570,"n":20,"p50_ns":18894083,"p95_ns":31692529,"peak_ns":174245716}}
BDM_BENCH {"case":"common","first_ns":21035513,"path":"BdmApp.filtered_media","raw_ns":[19215778,25303491,17535773,29384623,17188519,26889479,17365216,25960543,28210597,25774853,22462275,16631178,17633250,17979022,17216722,27205321,16519100,16264215,16809668,25361113],"rows":100000,"seed":17,"warm":{"mean_ns":21345536,"n":20,"p50_ns":17979022,"p95_ns":28210597,"peak_ns":29384623}}
BDM_BENCH {"case":"rare","first_ns":5193525,"path":"BdmApp.filtered_media","raw_ns":[5036738,5237000,4959642,5051781,4813511,5279344,8853576,8532722,8598631,8159950,4959982,6968943,5020534,4998560,5285002,8425160,4824347,4832900,5330551,5365805],"rows":100000,"seed":17,"warm":{"mean_ns":6026733,"n":20,"p50_ns":5237000,"p95_ns":8598631,"peak_ns":8853576}}
BDM_BENCH {"case":"combined","first_ns":20422508,"path":"BdmApp.filtered_media","raw_ns":[23968718,19205322,28436457,34190417,31338084,26444632,26191131,18775323,30529936,29398438,20359362,18846140,20752126,18876696,19838547,26414346,17973102,17923949,18404765,18585386],"rows":100000,"seed":17,"warm":{"mean_ns":23322643,"n":20,"p50_ns":20359362,"p95_ns":31338084,"peak_ns":34190417}}
BDM_BENCH {"case":"absent","first_ns":5288748,"path":"BdmApp.filtered_media","raw_ns":[5229599,4715733,7236577,4773621,10116611,8088632,4842625,4728193,8193671,7979838,9660153,4749135,4767111,4910748,7310088,4448371,4499478,4631647,4496183,4580290],"rows":100000,"seed":17,"warm":{"mean_ns":5997915,"n":20,"p50_ns":4773621,"p95_ns":9660153,"peak_ns":10116611}}
test desktop_bench::desktop_filter_latency ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 130 filtered out; finished in 2.54s


MEASUREMENT 100000 0 2.5402 63752
```

## 500000

```text
running 1 test
BDM_BENCH {"case":"all","first_ns":199459406,"path":"BdmApp.filtered_media","raw_ns":[318089129,113371081,132819670,113380245,133658896,157159216,156762898,107992127,107177398,106954862,109518043,148876900,115077529,122524187,133548520,107390224,105677891,144802515,158037283,158132905],"rows":500000,"seed":17,"warm":{"mean_ns":137547575,"n":20,"p50_ns":122524187,"p95_ns":158132905,"peak_ns":318089129}}
BDM_BENCH {"case":"common","first_ns":115880787,"path":"BdmApp.filtered_media","raw_ns":[108911259,126770615,98934844,85765207,136788036,107701799,146217019,97840263,371923019,97893043,84218074,117333652,156552077,135263577,96465004,133250090,170600698,105340512,104161109,163704099],"rows":500000,"seed":17,"warm":{"mean_ns":132281699,"n":20,"p50_ns":108911259,"p95_ns":170600698,"peak_ns":371923019}}
BDM_BENCH {"case":"rare","first_ns":28175879,"path":"BdmApp.filtered_media","raw_ns":[27155474,41167572,24788353,25314688,27711963,28146839,44527735,25283330,72502080,24951720,25058120,52996794,33859823,44091747,24707238,24172341,39978482,42181605,25120405,24746390],"rows":500000,"seed":17,"warm":{"mean_ns":33923134,"n":20,"p50_ns":27155474,"p95_ns":52996794,"peak_ns":72502080}}
BDM_BENCH {"case":"combined","first_ns":106123884,"path":"BdmApp.filtered_media","raw_ns":[102685387,94955020,90258947,94675769,300872193,124045393,143328683,144035137,187031719,91616754,93346966,99643539,89340338,94435252,99319610,90130229,96696534,99264648,97859858,120428598],"rows":500000,"seed":17,"warm":{"mean_ns":117698528,"n":20,"p50_ns":97859858,"p95_ns":187031719,"peak_ns":300872193}}
BDM_BENCH {"case":"absent","first_ns":36733193,"path":"BdmApp.filtered_media","raw_ns":[34800618,23396233,23998241,23141759,29039687,28843440,37344805,22945093,23559430,23365286,24430000,23504484,23636111,23987322,22899901,23422921,22986121,23833180,37906878,23594693],"rows":500000,"seed":17,"warm":{"mean_ns":26031810,"n":20,"p50_ns":23594693,"p95_ns":37344805,"peak_ns":37906878}}
test desktop_bench::desktop_filter_latency ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 130 filtered out; finished in 12.97s


MEASUREMENT 500000 0 12.9785 272320
```

## 1000000

```text
running 1 test
BDM_BENCH {"case":"all","first_ns":823788420,"path":"BdmApp.filtered_media","raw_ns":[232874975,227099637,339055879,246213629,307566585,248542091,262048846,354956978,279560288,289770681,494661029,286134535,268855916,229167736,303774610,357917798,250245141,353849788,280656102,301447088],"rows":1000000,"seed":17,"warm":{"mean_ns":295719966,"n":20,"p50_ns":280656102,"p95_ns":357917798,"peak_ns":494661029}}
BDM_BENCH {"case":"common","first_ns":236549473,"path":"BdmApp.filtered_media","raw_ns":[181638753,264640280,615703849,241309682,206732081,193412429,581006541,269045191,281218780,236628190,194080643,321669638,250082215,268150596,293490026,202663315,262402240,315430763,262371839,213447767],"rows":1000000,"seed":17,"warm":{"mean_ns":282756240,"n":20,"p50_ns":262371839,"p95_ns":581006541,"peak_ns":615703849}}
BDM_BENCH {"case":"rare","first_ns":59926129,"path":"BdmApp.filtered_media","raw_ns":[50094781,299158921,71067545,80741237,306001538,57457293,80328384,98138200,72762276,54048502,59847480,108971733,64538095,252925539,48825603,50742715,54093340,74382324,57038091,82530396],"rows":1000000,"seed":17,"warm":{"mean_ns":101184699,"n":20,"p50_ns":71067545,"p95_ns":299158921,"peak_ns":306001538}}
BDM_BENCH {"case":"combined","first_ns":182192689,"path":"BdmApp.filtered_media","raw_ns":[238433517,187983990,237323588,206810795,200175290,176713519,177050088,315899420,244226648,212621295,454018435,223829844,227562935,307384766,207517537,265679063,194693262,235116015,342201981,200820534],"rows":1000000,"seed":17,"warm":{"mean_ns":242803126,"n":20,"p50_ns":223829844,"p95_ns":342201981,"peak_ns":454018435}}
BDM_BENCH {"case":"absent","first_ns":45730600,"path":"BdmApp.filtered_media","raw_ns":[46050011,46788640,73645288,49398747,62533541,46018008,49411226,75279778,71923326,48105126,82028058,46359943,53892381,46317400,63426067,53508848,46477861,138958016,48707775,45538444],"rows":1000000,"seed":17,"warm":{"mean_ns":59718424,"n":20,"p50_ns":49398747,"p95_ns":82028058,"peak_ns":138958016}}
test desktop_bench::desktop_filter_latency ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 130 filtered out; finished in 27.77s


MEASUREMENT 1000000 0 27.7732 533964
```

## crop1

```text
running 1 test
BDM_BENCH {"input":"3442x2160 JPEG","output":"2976x1792 PNG","path":"BdmApp.editor_start+editor_poll","raw_ns":[31107,11618,4086,19830,26701,15774,18739,9975,20701,15483,15724,21543,21482,19910,18758,18127,21512,14773,11598,15313,10115,15614,32980,12879,17296,13620,14011,11157,11067,12088,10275,11397,19970,15023,15253,14071,14151,12819,15764,15523,15453,14912,13310,14081,11788,13721,13039,18578,14842,20972,15644,8443,8393,29474,9324,58629,8854,9214,4246,8663,11978,11467,17055,68153,15934,14392,44447,18728,13671,11958,13450,16735,14462,19439,25899,26019,24968,23285,21823,19740,20341,18498,18708,16425,21262,28212,189566,31097,26420,72069,29134,69916,25809,23455,104949,23986,22353,24758,26240,23085,21032,20171,20521,20761,110146,20732,25088,23655,24187,16796,15814,17546,15844,21332,9495,15804,17527,22013,21422,20441,20150,19239,17797,21933,17968,15523,19079,16925,6710,17145,15033,18077,29134,24077,21001,20231,17967,21562,19779,44136,26550,21682,4207,16805,17687,2794,3195,8874,2924,2313,3786,4928,18127,2584,9815,10907,7702,9073,12659,14521,7721,5749,4097,9084,13921,2274,3065,310709],"selection":"3000x1800","source_sha256":"f1e58955359aeca437247408b93c601423a10ac71e14ff409c5c85e858cf4b71","total_ns":864081195,"ui_poll":{"mean_ns":21731,"n":168,"p50_ns":16925,"p95_ns":44447,"peak_ns":310709}}
test image_editor::tests::large_jpeg_crop_save_reports_worker_and_ui_poll_time ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 130 filtered out; finished in 2.60s


MEASUREMENT crop1 0 2.6125 141228
```

## crop2

```text
running 1 test
BDM_BENCH {"input":"3442x2160 JPEG","output":"2976x1792 PNG","path":"BdmApp.editor_start+editor_poll","raw_ns":[31868,12849,7591,12770,8523,4106,5128,4897,4486,10316,71468,7782,14482,12649,13921,5008,11607,16265,8303,5378,16615,15794,17707,5868,13851,10195,13610,14992,13731,27701,11928,22023,14481,20381,19529,17456,20511,17887,20691,38258,18297,14272,17086,15153,24096,6340,11026,11488,14912,9555,14882,14772,10275,8423,12439,10505,10055,14432,14202,8143,14823,92399,9855,13420,17857,19770,21543,23545,19370,20251,18769,25348,17156,20321,20451,10696,19780,12069,29124,18147,6399,14272,12879,7691,15273,13270,12850,15814,16275,15894,14412,11928,147392,6720,7441,9494,7531,20291,6030,5368,29885,4086,9885,7922,16375,4647,3395,14942,4297,5308,23576,11558,5989,6249,12619,14122,11377,7822,21663,11678,12509,9985,10115,10375,7592,6740,11397,21542,12759,9845,12839,8302,9574,6710,10887,7872,10296,10596,13591,15103,13330,9915,14482,10195,13731,8884,14993,17317,6590,8483,12379,11748,6049,16806,12349,13881,433855],"selection":"3000x1800","source_sha256":"f1e58955359aeca437247408b93c601423a10ac71e14ff409c5c85e858cf4b71","total_ns":802352235,"ui_poll":{"mean_ns":17617,"n":157,"p50_ns":12839,"p95_ns":29124,"peak_ns":433855}}
test image_editor::tests::large_jpeg_crop_save_reports_worker_and_ui_poll_time ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 130 filtered out; finished in 2.77s


MEASUREMENT crop2 0 2.7744 141188
```

## crop3

```text
running 1 test
BDM_BENCH {"input":"3442x2160 JPEG","output":"2976x1792 PNG","path":"BdmApp.editor_start+editor_poll","raw_ns":[54612,16866,8593,13440,12709,16716,18258,19360,9244,19039,13881,3385,11127,7291,19109,5088,21733,19349,62825,16364,15053,16104,12609,31447,17075,12819,11368,9244,28343,23245,18738,14863,26110,13280,12108,9254,12389,14562,12509,14102,8533,11197,10195,9274,13480,7962,9765,7851,5178,6129,16495,6570,12298,19059,13991,18117,12379,3425,9885,7471,4487,6760,3014,4637,7491,4657,4657,4156,5007,4477,15734,15383,8874,11588,5999,3024,2904,3936,3235,4787,3085,3085,3004,9895,3496,4738,8472,5569,10356,7090,4667,3876,2964,4476,3586,6370,4176,4057,2834,6950,3615,5068,103797,3094,2564,19309,10656,6940,1402,2003,5618,5288,4607,1342,21943,17586,18388,3415,6941,3064,2624,2363,2584,2373,1832,1542,2724,12268,1612,1863,8754,2614,16555,1683,1562,2704,8823,2464,2514,3045,4137,1613,2013,1853,18318,6019,5648,1252,1743,16996,4507,4687,2734,2334,3174,14542,5108,1593,1412,4748,7381,10045,8222,3495,1272,196717],"selection":"3000x1800","source_sha256":"f1e58955359aeca437247408b93c601423a10ac71e14ff409c5c85e858cf4b71","total_ns":850663482,"ui_poll":{"mean_ns":10793,"n":166,"p50_ns":6760,"p95_ns":21943,"peak_ns":196717}}
test image_editor::tests::large_jpeg_crop_save_reports_worker_and_ui_poll_time ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 130 filtered out; finished in 2.55s


MEASUREMENT crop3 0 2.5735 140888
```

## 默认桌面回归

```text
Finished `test` profile [unoptimized] target(s) in 0.16s
     Running unittests src/main.rs (target/debug/build/bdm-desktop/0c22155e93c6014e/out/bdm_desktop-0c22155e93c6014e)

running 131 tests
test agent_board::tests::agent_board_renders_live_review_and_completed_items ... ok
test agent_sync::tests::retry_refreshes_stale_jpeg_path_before_decoder_and_local_edit_defers_polling ... ok
test api_profiles::tests::endpoint_changes_need_new_keys_and_failed_writes_preserve_previous_profile ... ok
test api_profiles::tests::independent_profile_keys_survive_rename_and_index_changes ... ok
test api_profiles::tests::invalid_keys_and_metadata_cannot_overwrite_saved_values ... ok
test agent_sync::tests::native_external_crop_refreshes_path_and_failed_texture_without_agent_audit ... ok
test api_profiles::tests::no_auth_profiles_can_be_saved_without_accessing_credential_storage ... ok
test app::tests::edited_download_minimum_survives_save_and_restart ... ok
test app::tests::preferences_persist_without_sample_library_or_review_data ... ok
test app::tests::screenshot_run_does_not_save_user_preferences ... ok
test api_profiles::tests::keys_never_reach_preferences_logs_or_cancelled_forms ... ok
test catalog::tests::add_dialog_renders_at_both_sizes_and_escape_discards_pending_result ... ok
test catalog::tests::add_duplicate_and_restart_keep_identity_counts_and_order ... ok
test catalog::tests::automatic_candidates_keep_both_sites_and_save_only_the_selected_identity ... ok
test catalog::tests::cancelled_or_old_results_never_populate_a_new_dialog ... ok
test catalog::tests::credential_recovery_keeps_input_and_discards_previous_lookup ... ok
test catalog::tests::authentication_recovery_actions_render_and_escape_clears_key_draft ... ok
test catalog::tests::download_queries_save_without_remote_tag_identity_and_survive_restart ... ok
test catalog::tests::errors_edits_and_wrong_categories_preserve_input_and_records ... ok
test catalog::tests::explicit_anonymous_recovery_never_reads_or_changes_saved_credentials ... ok
test catalog::tests::local_character_collections_without_remote_identity_can_load ... ok
test catalog::tests::downloaded_character_artists_refresh_without_restart_and_open_the_shared_image ... ok
test catalog::tests::prefix_candidate_requires_selection_and_confirmation_before_saving ... ok
test catalog::tests::preview_capture_and_missing_database_gate_all_real_work ... ok
test catalog::tests::safe_lookup_uses_the_shared_danbooru_account_and_correct_label ... ok
test catalog::tests::selected_source_account_status_uses_its_own_saved_identity ... ok
test catalog::tests::storage_failure_and_nonempty_deletion_do_not_mutate_visible_records ... ok
test collections::tests::changed_media_scope_requires_reconfirmation_before_any_mutation ... ok
test collections::tests::collection_confirmation_freezes_selection_and_escape_preserves_records ... ok
test collections::tests::deleting_artists_removes_unique_media_from_every_view_and_prunes_state ... ok
test collections::tests::deleting_character_removes_shared_images_but_keeps_unselected_artist_records ... ok
test collections::tests::empty_collection_and_last_collection_do_not_leave_orphaned_media ... ok
test collections::tests::production_record_deletion_and_invalid_scopes_cannot_report_success ... ok
test desktop_bench::check_fixture_counts_order_and_nearest_rank ... ok
test desktop_bench::desktop_filter_latency ... ignored, opt-in desktop filter benchmark; synthetic metadata only
test diagnostics::tests::oversized_log_rotates_without_losing_previous_session ... ok
test diagnostics::tests::panic_child ... ok
test diagnostics::tests::panic_report_and_recent_actions_survive_process_exit ... ok
test gallery::tests::artist_collection_card_keeps_one_review_scope_across_artists_and_unattributed_images ... ok
test catalog::tests::website_verification_preserves_tag_and_wraps_recovery_prompt ... ok
test gallery::tests::cancelling_or_navigating_exits_delete_selection_without_removing_records ... ok
test gallery::tests::collection_search_accepts_display_names_and_raw_tags ... ok
test gallery::tests::coverage_filters_match_dashboard_numerators ... ok
test gallery::tests::latest_import_and_rating_sorts_are_deterministic ... ok
test gallery::tests::live_filters_compose_and_do_not_change_action_scope ... ok
test gallery::tests::collection_cards_use_body_text_for_names_and_counts ... ok
test gallery::tests::selecting_thumbnail_does_not_open_detail ... ok
test gelbooru_settings::tests::settings_store_keys_separately_and_blank_keys_cannot_cross_accounts ... ok
test gallery::tests::toolbar_delete_selects_cards_before_opening_frozen_confirmation ... ok
test image_editor::crop::tests::moving_a_crop_with_roundoff_outside_the_image_does_not_panic ... ok
test image_editor::crop::tests::ratios_stay_inside_image_for_all_directions_and_moves_keep_size ... ok
test image_editor::crop::tests::sixteen_nine_crop_can_be_dragged_after_ratio_selection ... ok
test image_editor::crop::tests::centered_ratios_can_be_moved_at_image_boundaries ... ok
test image_editor::tests::background_save_keeps_review_responsive_during_database_wait_and_cancels_before_commit ... ok
test image_editor::tests::clicking_the_selected_ratio_cancels_without_writing_the_image ... ok
test image_editor::tests::completed_save_delivered_after_navigation_updates_its_image_without_resetting_new_editor ... ok
test image_editor::tests::crop_and_inpainting_honor_confirmation_mode_and_snapshot_it_when_started ... ok
test image_editor::tests::crop_confirmation_saves_in_one_click_independently_of_inpainting_confirmation ... ok
test image_editor::tests::large_jpeg_crop_save_reports_worker_and_ui_poll_time ... ignored, opt-in large-image crop timing; synthetic catalog only
test image_editor::tests::redownload_worker_reports_source_failure_and_success_refreshes_closed_review ... ok
test image_editor::tests::selection_transform_survives_zoom_pan_and_reset_discards_preview_state ... ok
test ingest::tests::active_download_keeps_text_work_manual ... ok
test image_editor::tests::direct_save_cancel_stale_result_and_image_switch_preserve_current_file ... ok
test media_review::tests::canvas_scroll_drag_and_image_switch_change_only_viewport ... ok
test media_review::tests::crop_drag_moves_and_resizes_selection_without_panning_review_canvas ... ok
test media_review::tests::empty_optimization_tabs_follow_target_job_history_and_ignore_stale_flags ... ok
test ingest::tests::review_defaults_to_thumbnail_and_original_requires_explicit_loading ... ok
test media_review::tests::grouped_display_preserves_all_terms_and_recognizes_spaced_ordinary_labels ... ok
test media_review::tests::failed_review_save_does_not_advance_or_clear_deletion_mark ... ok
test media_review::tests::keep_action_is_clickable_below_long_text_and_cancels_only_current_deletion_mark ... ok
test media_review::tests::keyboard_decisions_advance_in_snapshot_and_last_rejection_requires_confirmation ... ok
test media_review::tests::inpainting_entry_and_manual_selection_keep_review_context_at_supported_sizes ... ok
test media_review::tests::original_tag_groups_use_source_categories_without_losing_tokens_or_copy_text ... ok
test media_review::tests::pass_and_reject_buttons_keep_rejections_in_the_confirmation_queue ... ok
test media_review::tests::tag_chips_share_a_baseline_and_wrap_long_names_inside_the_panel ... ok
test media_review::tests::long_text_tabs_keep_review_window_and_action_inside_small_and_large_viewports ... ok
test media_review::tests::visible_boxes_belong_to_current_pixels_and_distinguish_watermarks_from_stickers ... ok
test media_review::tests::zoom_keeps_pointer_pixel_fixed_and_pan_cannot_lose_image ... ok
test model::tests::accepts_http_and_https_but_rejects_credentials_and_invalid_endpoints ... ok
test model::tests::complete_coverage_is_intersection ... ok
test model::tests::context_scope_is_independent_of_display_filters ... ok
test model::tests::legacy_and_duplicate_profiles_get_distinct_stable_credential_ids ... ok
test media_review::tests::three_rows_keep_all_ratios_visible_and_crop_selection_does_not_move_the_canvas ... ok
test pages::tests::task_status_cards_are_global_on_dashboard_and_absent_from_collection_pages ... ok
test paths::tests::development_defaults_stay_in_repository ... ok
test paths::tests::portable_marker_takes_precedence_over_repository_discovery ... ok
test quality::tests::distributions_count_each_character_once_per_image ... ok
test quality::tests::inspection_detects_flat_changed_unreadable_and_missing_files_without_writes ... ok
test quality::tests::quality_page_renders_filtered_scope_and_navigation_closes_it ... ok
test quality::tests::rescoring_tracks_text_mode_and_pending_deletions ... ok
test quality::tests::scoring_respects_text_mode_resolution_duplicate_and_file_gates ... ok
test quality::tests::screen_runs_before_text_and_requires_a_current_passing_decision ... ok
test quality::tests::screening_score_is_bound_to_the_checked_pixels ... ok
test quality::tests::unrated_is_distinct_from_zero_and_always_sorts_last ... ok
test redownload::tests::redownload_click_requires_confirmation_and_cancel_preserves_review ... ok
test redownload::tests::redownload_disconnect_is_reported_even_after_review_closes ... ok
test redownload::tests::redownload_progress_blocks_review_shortcuts_and_keeps_async_errors_visible ... ok
test review::tests::confirmed_scope_only_deletes_listed_items_and_prunes_stale_references ... ok
test review::tests::context_navigation_stays_in_scope_and_deleting_last_item_closes_detail ... ok
test review::tests::leaving_review_opens_confirmation_and_escape_cancels_without_deleting ... ok
test review::tests::production_deletion_requires_an_adapter_and_cannot_claim_success ... ok
test review::tests::rejection_and_cancel_preserve_media_metadata_and_associations ... ok
test pages::tests::every_page_renders_at_supported_sizes ... ok
test similarity_review::tests::original_preference_loads_both_off_thread_and_navigation_discards_the_old_pair ... ok
test similarity_review::tests::save_error_keeps_pair_and_does_not_advance ... ok
test similarity_review::tests::scope_and_close_preserve_candidates_and_discard_late_original_replies ... ok
test sources::tests::credential_changes_discard_late_verification_and_tag_results ... ok
test sources::tests::failed_save_and_clear_preserve_previous_identity_and_key ... ok
test sources::tests::secure_save_reload_update_and_remove_do_not_persist_or_log_keys ... ok
test sources::tests::verification_uses_saved_credentials_and_surfaces_failures_without_keys ... ok
test tags::tests::artist_page_query_collections_do_not_become_artist_tags ... ok
test tags::tests::counts_are_unique_images_and_category_filter_uses_full_list ... ok
test tags::tests::every_tag_is_reachable_once_and_shrinking_results_clamps_page ... ok
test similarity_review::tests::large_visual_comparison_keeps_buttons_outside_artwork_and_advances_decisions ... ok
test tags::tests::media_deletion_invalidates_cached_counts_and_rules_refresh_changes_categories ... ok
test tags::tests::idle_frames_reuse_summary_and_draw_only_visible_rows_for_793_tags ... ok
test thumbnails::tests::failed_decode_is_cached_until_invalidation ... ok
test workflows::tests::active_processing_blocks_download_before_creating_jobs_or_reading_credentials ... ok
test thumbnails::tests::bounded_cache_keeps_recent_images_and_discards_stale_replies ... ok
test workflows::tests::applied_relationships_stay_off_collection_page_and_settings_open_only_on_request ... ok
test workflows::tests::completed_and_superseded_tasks_leave_dashboard_clean_and_history_stays_available ... ok
test workflows::tests::cached_source_relationships_process_on_character_page_without_network_and_survive_reopen ... ok
test workflows::tests::explicit_pause_prevents_new_imports_from_restarting_analysis ... ok
test workflows::tests::invalid_configuration_never_creates_a_resumable_job ... ok
test workflows::tests::imported_local_tags_are_not_review_optimization_results_and_reading_starts_no_jobs ... ok
test workflows::tests::missing_original_notice_tracks_current_files_without_erasing_other_errors ... ok
test workflows::tests::optimization_skips_existing_output_by_default_and_overwrite_is_explicit ... ok
test workflows::tests::pipeline_analyzes_during_download_without_text_jobs_or_missing_model_loop ... ok
test workflows::tests::review_generated_targets_are_independent_and_pending_review_outputs_stay_visible ... ok
test workflows::tests::scan_completion_opens_visual_pairs_but_never_interrupts_an_existing_review ... ok
test workflows::tests::similarity_candidates_are_sorted_scoped_and_paginated_without_dispatch ... ok

test result: ok. 129 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out; finished in 5.16s
```

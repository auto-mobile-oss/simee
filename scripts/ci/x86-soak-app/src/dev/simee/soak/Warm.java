package dev.simee.soak;

/** 200 methods that are different and get hot, so that ART's JIT compiles each while it runs, from two threads at once. Throwaway (#4838). */
final class Warm {
    static final int METHODS = 200, TURNS = 40, LOOPS = 1500;

    static int m0(int x, int n) { for (int i = 0; i < n; i++) x = (x * 814236533 + 1071748572) ^ (x >>> 20); return x; }
    static int m1(int x, int n) { for (int i = 0; i < n; i++) x = (x * 171197279 + 62037082) ^ (x >>> 6); return x; }
    static int m2(int x, int n) { for (int i = 0; i < n; i++) x = (x * 343631629 + 459472825) ^ (x >>> 5); return x; }
    static int m3(int x, int n) { for (int i = 0; i < n; i++) x = (x * 70016483 + 867645206) ^ (x >>> 7); return x; }
    static int m4(int x, int n) { for (int i = 0; i < n; i++) x = (x * 8950021 + 349415142) ^ (x >>> 26); return x; }
    static int m5(int x, int n) { for (int i = 0; i < n; i++) x = (x * 814691993 + 270432506) ^ (x >>> 23); return x; }
    static int m6(int x, int n) { for (int i = 0; i < n; i++) x = (x * 320923201 + 991572259) ^ (x >>> 3); return x; }
    static int m7(int x, int n) { for (int i = 0; i < n; i++) x = (x * 501591007 + 486891320) ^ (x >>> 13); return x; }
    static int m8(int x, int n) { for (int i = 0; i < n; i++) x = (x * 380596595 + 77406378) ^ (x >>> 9); return x; }
    static int m9(int x, int n) { for (int i = 0; i < n; i++) x = (x * 110105997 + 752117876) ^ (x >>> 3); return x; }
    static int m10(int x, int n) { for (int i = 0; i < n; i++) x = (x * 226283633 + 595287353) ^ (x >>> 5); return x; }
    static int m11(int x, int n) { for (int i = 0; i < n; i++) x = (x * 154461835 + 674255190) ^ (x >>> 27); return x; }
    static int m12(int x, int n) { for (int i = 0; i < n; i++) x = (x * 304959867 + 149031969) ^ (x >>> 14); return x; }
    static int m13(int x, int n) { for (int i = 0; i < n; i++) x = (x * 54748103 + 279373319) ^ (x >>> 27); return x; }
    static int m14(int x, int n) { for (int i = 0; i < n; i++) x = (x * 557143385 + 279473158) ^ (x >>> 20); return x; }
    static int m15(int x, int n) { for (int i = 0; i < n; i++) x = (x * 612190415 + 942329974) ^ (x >>> 20); return x; }
    static int m16(int x, int n) { for (int i = 0; i < n; i++) x = (x * 886943589 + 799616988) ^ (x >>> 21); return x; }
    static int m17(int x, int n) { for (int i = 0; i < n; i++) x = (x * 991304279 + 638355679) ^ (x >>> 9); return x; }
    static int m18(int x, int n) { for (int i = 0; i < n; i++) x = (x * 927539143 + 978155883) ^ (x >>> 28); return x; }
    static int m19(int x, int n) { for (int i = 0; i < n; i++) x = (x * 343825605 + 530620652) ^ (x >>> 25); return x; }
    static int m20(int x, int n) { for (int i = 0; i < n; i++) x = (x * 388286797 + 820133268) ^ (x >>> 27); return x; }
    static int m21(int x, int n) { for (int i = 0; i < n; i++) x = (x * 418843267 + 683260689) ^ (x >>> 27); return x; }
    static int m22(int x, int n) { for (int i = 0; i < n; i++) x = (x * 3090685 + 280372694) ^ (x >>> 18); return x; }
    static int m23(int x, int n) { for (int i = 0; i < n; i++) x = (x * 743322893 + 634529931) ^ (x >>> 19); return x; }
    static int m24(int x, int n) { for (int i = 0; i < n; i++) x = (x * 614996941 + 353131242) ^ (x >>> 25); return x; }
    static int m25(int x, int n) { for (int i = 0; i < n; i++) x = (x * 544965819 + 562293230) ^ (x >>> 10); return x; }
    static int m26(int x, int n) { for (int i = 0; i < n; i++) x = (x * 550317191 + 716045364) ^ (x >>> 14); return x; }
    static int m27(int x, int n) { for (int i = 0; i < n; i++) x = (x * 285901133 + 694543151) ^ (x >>> 28); return x; }
    static int m28(int x, int n) { for (int i = 0; i < n; i++) x = (x * 490360325 + 169070216) ^ (x >>> 13); return x; }
    static int m29(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1018338061 + 315306884) ^ (x >>> 5); return x; }
    static int m30(int x, int n) { for (int i = 0; i < n; i++) x = (x * 586305075 + 620395691) ^ (x >>> 7); return x; }
    static int m31(int x, int n) { for (int i = 0; i < n; i++) x = (x * 759469717 + 216464147) ^ (x >>> 11); return x; }
    static int m32(int x, int n) { for (int i = 0; i < n; i++) x = (x * 676468589 + 965749792) ^ (x >>> 18); return x; }
    static int m33(int x, int n) { for (int i = 0; i < n; i++) x = (x * 767280881 + 990098923) ^ (x >>> 27); return x; }
    static int m34(int x, int n) { for (int i = 0; i < n; i++) x = (x * 754564267 + 778774799) ^ (x >>> 6); return x; }
    static int m35(int x, int n) { for (int i = 0; i < n; i++) x = (x * 643552727 + 797230913) ^ (x >>> 15); return x; }
    static int m36(int x, int n) { for (int i = 0; i < n; i++) x = (x * 397841429 + 822685502) ^ (x >>> 24); return x; }
    static int m37(int x, int n) { for (int i = 0; i < n; i++) x = (x * 287159117 + 971396589) ^ (x >>> 24); return x; }
    static int m38(int x, int n) { for (int i = 0; i < n; i++) x = (x * 945172067 + 557824501) ^ (x >>> 19); return x; }
    static int m39(int x, int n) { for (int i = 0; i < n; i++) x = (x * 719355571 + 921318907) ^ (x >>> 9); return x; }
    static int m40(int x, int n) { for (int i = 0; i < n; i++) x = (x * 526320333 + 699586934) ^ (x >>> 23); return x; }
    static int m41(int x, int n) { for (int i = 0; i < n; i++) x = (x * 456633529 + 133423223) ^ (x >>> 3); return x; }
    static int m42(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1068206413 + 66532964) ^ (x >>> 18); return x; }
    static int m43(int x, int n) { for (int i = 0; i < n; i++) x = (x * 285839965 + 15755784) ^ (x >>> 28); return x; }
    static int m44(int x, int n) { for (int i = 0; i < n; i++) x = (x * 563401711 + 727805069) ^ (x >>> 10); return x; }
    static int m45(int x, int n) { for (int i = 0; i < n; i++) x = (x * 203253739 + 429712897) ^ (x >>> 4); return x; }
    static int m46(int x, int n) { for (int i = 0; i < n; i++) x = (x * 123117733 + 835674403) ^ (x >>> 23); return x; }
    static int m47(int x, int n) { for (int i = 0; i < n; i++) x = (x * 307767935 + 872741733) ^ (x >>> 19); return x; }
    static int m48(int x, int n) { for (int i = 0; i < n; i++) x = (x * 300674823 + 486027836) ^ (x >>> 25); return x; }
    static int m49(int x, int n) { for (int i = 0; i < n; i++) x = (x * 433531455 + 627272048) ^ (x >>> 25); return x; }
    static int m50(int x, int n) { for (int i = 0; i < n; i++) x = (x * 421509685 + 898898589) ^ (x >>> 21); return x; }
    static int m51(int x, int n) { for (int i = 0; i < n; i++) x = (x * 337432907 + 25701296) ^ (x >>> 27); return x; }
    static int m52(int x, int n) { for (int i = 0; i < n; i++) x = (x * 247079399 + 599400213) ^ (x >>> 25); return x; }
    static int m53(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1055463787 + 96898237) ^ (x >>> 23); return x; }
    static int m54(int x, int n) { for (int i = 0; i < n; i++) x = (x * 129683329 + 948242618) ^ (x >>> 26); return x; }
    static int m55(int x, int n) { for (int i = 0; i < n; i++) x = (x * 624856733 + 658540211) ^ (x >>> 15); return x; }
    static int m56(int x, int n) { for (int i = 0; i < n; i++) x = (x * 672248989 + 228233814) ^ (x >>> 20); return x; }
    static int m57(int x, int n) { for (int i = 0; i < n; i++) x = (x * 297249187 + 909872799) ^ (x >>> 24); return x; }
    static int m58(int x, int n) { for (int i = 0; i < n; i++) x = (x * 362472571 + 1036153978) ^ (x >>> 6); return x; }
    static int m59(int x, int n) { for (int i = 0; i < n; i++) x = (x * 400912205 + 368846787) ^ (x >>> 5); return x; }
    static int m60(int x, int n) { for (int i = 0; i < n; i++) x = (x * 341462745 + 189955344) ^ (x >>> 28); return x; }
    static int m61(int x, int n) { for (int i = 0; i < n; i++) x = (x * 381188921 + 662055713) ^ (x >>> 27); return x; }
    static int m62(int x, int n) { for (int i = 0; i < n; i++) x = (x * 163403173 + 485986637) ^ (x >>> 22); return x; }
    static int m63(int x, int n) { for (int i = 0; i < n; i++) x = (x * 231917559 + 162475101) ^ (x >>> 27); return x; }
    static int m64(int x, int n) { for (int i = 0; i < n; i++) x = (x * 406203057 + 75322268) ^ (x >>> 23); return x; }
    static int m65(int x, int n) { for (int i = 0; i < n; i++) x = (x * 710520149 + 402982275) ^ (x >>> 13); return x; }
    static int m66(int x, int n) { for (int i = 0; i < n; i++) x = (x * 711847715 + 830144384) ^ (x >>> 23); return x; }
    static int m67(int x, int n) { for (int i = 0; i < n; i++) x = (x * 823844961 + 910719188) ^ (x >>> 9); return x; }
    static int m68(int x, int n) { for (int i = 0; i < n; i++) x = (x * 453374131 + 686860151) ^ (x >>> 17); return x; }
    static int m69(int x, int n) { for (int i = 0; i < n; i++) x = (x * 559917795 + 823798852) ^ (x >>> 14); return x; }
    static int m70(int x, int n) { for (int i = 0; i < n; i++) x = (x * 575618419 + 517637651) ^ (x >>> 4); return x; }
    static int m71(int x, int n) { for (int i = 0; i < n; i++) x = (x * 373369907 + 668933797) ^ (x >>> 8); return x; }
    static int m72(int x, int n) { for (int i = 0; i < n; i++) x = (x * 711710617 + 346553765) ^ (x >>> 25); return x; }
    static int m73(int x, int n) { for (int i = 0; i < n; i++) x = (x * 989360795 + 580932980) ^ (x >>> 6); return x; }
    static int m74(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1024364489 + 744692325) ^ (x >>> 13); return x; }
    static int m75(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1062471053 + 141664030) ^ (x >>> 28); return x; }
    static int m76(int x, int n) { for (int i = 0; i < n; i++) x = (x * 468037235 + 361875145) ^ (x >>> 24); return x; }
    static int m77(int x, int n) { for (int i = 0; i < n; i++) x = (x * 901807039 + 446428924) ^ (x >>> 8); return x; }
    static int m78(int x, int n) { for (int i = 0; i < n; i++) x = (x * 31789565 + 646757009) ^ (x >>> 6); return x; }
    static int m79(int x, int n) { for (int i = 0; i < n; i++) x = (x * 491964113 + 597301536) ^ (x >>> 3); return x; }
    static int m80(int x, int n) { for (int i = 0; i < n; i++) x = (x * 713774957 + 225706872) ^ (x >>> 18); return x; }
    static int m81(int x, int n) { for (int i = 0; i < n; i++) x = (x * 435649223 + 530269473) ^ (x >>> 18); return x; }
    static int m82(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1069479537 + 91766371) ^ (x >>> 19); return x; }
    static int m83(int x, int n) { for (int i = 0; i < n; i++) x = (x * 123767517 + 420562393) ^ (x >>> 20); return x; }
    static int m84(int x, int n) { for (int i = 0; i < n; i++) x = (x * 273205089 + 124970618) ^ (x >>> 13); return x; }
    static int m85(int x, int n) { for (int i = 0; i < n; i++) x = (x * 938832797 + 894286410) ^ (x >>> 11); return x; }
    static int m86(int x, int n) { for (int i = 0; i < n; i++) x = (x * 713777719 + 640764910) ^ (x >>> 17); return x; }
    static int m87(int x, int n) { for (int i = 0; i < n; i++) x = (x * 870100035 + 827065234) ^ (x >>> 25); return x; }
    static int m88(int x, int n) { for (int i = 0; i < n; i++) x = (x * 376694241 + 773850583) ^ (x >>> 4); return x; }
    static int m89(int x, int n) { for (int i = 0; i < n; i++) x = (x * 739884277 + 224745214) ^ (x >>> 4); return x; }
    static int m90(int x, int n) { for (int i = 0; i < n; i++) x = (x * 349427629 + 632504342) ^ (x >>> 4); return x; }
    static int m91(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1047158197 + 689000819) ^ (x >>> 17); return x; }
    static int m92(int x, int n) { for (int i = 0; i < n; i++) x = (x * 15878539 + 209095537) ^ (x >>> 13); return x; }
    static int m93(int x, int n) { for (int i = 0; i < n; i++) x = (x * 624287051 + 774296420) ^ (x >>> 14); return x; }
    static int m94(int x, int n) { for (int i = 0; i < n; i++) x = (x * 415909489 + 453432613) ^ (x >>> 26); return x; }
    static int m95(int x, int n) { for (int i = 0; i < n; i++) x = (x * 412979591 + 1005909969) ^ (x >>> 23); return x; }
    static int m96(int x, int n) { for (int i = 0; i < n; i++) x = (x * 148518361 + 206266710) ^ (x >>> 26); return x; }
    static int m97(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1070265935 + 278497849) ^ (x >>> 21); return x; }
    static int m98(int x, int n) { for (int i = 0; i < n; i++) x = (x * 411726381 + 482002082) ^ (x >>> 16); return x; }
    static int m99(int x, int n) { for (int i = 0; i < n; i++) x = (x * 147668961 + 931469037) ^ (x >>> 18); return x; }
    static int m100(int x, int n) { for (int i = 0; i < n; i++) x = (x * 129705407 + 315505892) ^ (x >>> 6); return x; }
    static int m101(int x, int n) { for (int i = 0; i < n; i++) x = (x * 813674895 + 923447703) ^ (x >>> 26); return x; }
    static int m102(int x, int n) { for (int i = 0; i < n; i++) x = (x * 728868295 + 784663479) ^ (x >>> 28); return x; }
    static int m103(int x, int n) { for (int i = 0; i < n; i++) x = (x * 851077359 + 980572812) ^ (x >>> 12); return x; }
    static int m104(int x, int n) { for (int i = 0; i < n; i++) x = (x * 499232867 + 1002539854) ^ (x >>> 3); return x; }
    static int m105(int x, int n) { for (int i = 0; i < n; i++) x = (x * 796211275 + 896297459) ^ (x >>> 13); return x; }
    static int m106(int x, int n) { for (int i = 0; i < n; i++) x = (x * 135241873 + 166064109) ^ (x >>> 8); return x; }
    static int m107(int x, int n) { for (int i = 0; i < n; i++) x = (x * 980755885 + 1040696200) ^ (x >>> 9); return x; }
    static int m108(int x, int n) { for (int i = 0; i < n; i++) x = (x * 600806407 + 886261877) ^ (x >>> 25); return x; }
    static int m109(int x, int n) { for (int i = 0; i < n; i++) x = (x * 688999841 + 273826400) ^ (x >>> 4); return x; }
    static int m110(int x, int n) { for (int i = 0; i < n; i++) x = (x * 659170481 + 744687317) ^ (x >>> 20); return x; }
    static int m111(int x, int n) { for (int i = 0; i < n; i++) x = (x * 209697341 + 290035500) ^ (x >>> 21); return x; }
    static int m112(int x, int n) { for (int i = 0; i < n; i++) x = (x * 403968617 + 303436284) ^ (x >>> 14); return x; }
    static int m113(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1003476543 + 708421963) ^ (x >>> 20); return x; }
    static int m114(int x, int n) { for (int i = 0; i < n; i++) x = (x * 735308845 + 433862384) ^ (x >>> 14); return x; }
    static int m115(int x, int n) { for (int i = 0; i < n; i++) x = (x * 570805727 + 475618285) ^ (x >>> 17); return x; }
    static int m116(int x, int n) { for (int i = 0; i < n; i++) x = (x * 721038627 + 380350849) ^ (x >>> 10); return x; }
    static int m117(int x, int n) { for (int i = 0; i < n; i++) x = (x * 958767289 + 595551099) ^ (x >>> 16); return x; }
    static int m118(int x, int n) { for (int i = 0; i < n; i++) x = (x * 530284693 + 425496674) ^ (x >>> 19); return x; }
    static int m119(int x, int n) { for (int i = 0; i < n; i++) x = (x * 889738255 + 506679553) ^ (x >>> 21); return x; }
    static int m120(int x, int n) { for (int i = 0; i < n; i++) x = (x * 865478871 + 431332663) ^ (x >>> 28); return x; }
    static int m121(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1017829303 + 862213226) ^ (x >>> 11); return x; }
    static int m122(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1049370331 + 24555087) ^ (x >>> 9); return x; }
    static int m123(int x, int n) { for (int i = 0; i < n; i++) x = (x * 953191815 + 1054784344) ^ (x >>> 21); return x; }
    static int m124(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1055735471 + 333779434) ^ (x >>> 18); return x; }
    static int m125(int x, int n) { for (int i = 0; i < n; i++) x = (x * 822775495 + 990168885) ^ (x >>> 4); return x; }
    static int m126(int x, int n) { for (int i = 0; i < n; i++) x = (x * 666520829 + 121018402) ^ (x >>> 12); return x; }
    static int m127(int x, int n) { for (int i = 0; i < n; i++) x = (x * 693615101 + 815990458) ^ (x >>> 28); return x; }
    static int m128(int x, int n) { for (int i = 0; i < n; i++) x = (x * 695114371 + 709618207) ^ (x >>> 10); return x; }
    static int m129(int x, int n) { for (int i = 0; i < n; i++) x = (x * 469018267 + 930515651) ^ (x >>> 17); return x; }
    static int m130(int x, int n) { for (int i = 0; i < n; i++) x = (x * 458718957 + 715981120) ^ (x >>> 28); return x; }
    static int m131(int x, int n) { for (int i = 0; i < n; i++) x = (x * 678853881 + 598048712) ^ (x >>> 26); return x; }
    static int m132(int x, int n) { for (int i = 0; i < n; i++) x = (x * 716261435 + 504953214) ^ (x >>> 4); return x; }
    static int m133(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1057708423 + 910374279) ^ (x >>> 22); return x; }
    static int m134(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1041838067 + 1047427479) ^ (x >>> 21); return x; }
    static int m135(int x, int n) { for (int i = 0; i < n; i++) x = (x * 161040771 + 174173836) ^ (x >>> 25); return x; }
    static int m136(int x, int n) { for (int i = 0; i < n; i++) x = (x * 18507549 + 781724733) ^ (x >>> 20); return x; }
    static int m137(int x, int n) { for (int i = 0; i < n; i++) x = (x * 289333261 + 269141045) ^ (x >>> 17); return x; }
    static int m138(int x, int n) { for (int i = 0; i < n; i++) x = (x * 680367685 + 927239211) ^ (x >>> 22); return x; }
    static int m139(int x, int n) { for (int i = 0; i < n; i++) x = (x * 314222469 + 882625461) ^ (x >>> 23); return x; }
    static int m140(int x, int n) { for (int i = 0; i < n; i++) x = (x * 207113537 + 376152361) ^ (x >>> 18); return x; }
    static int m141(int x, int n) { for (int i = 0; i < n; i++) x = (x * 47563735 + 950896332) ^ (x >>> 25); return x; }
    static int m142(int x, int n) { for (int i = 0; i < n; i++) x = (x * 446691575 + 575070055) ^ (x >>> 28); return x; }
    static int m143(int x, int n) { for (int i = 0; i < n; i++) x = (x * 130475891 + 1005227297) ^ (x >>> 3); return x; }
    static int m144(int x, int n) { for (int i = 0; i < n; i++) x = (x * 736897497 + 439279076) ^ (x >>> 14); return x; }
    static int m145(int x, int n) { for (int i = 0; i < n; i++) x = (x * 104687617 + 624127661) ^ (x >>> 3); return x; }
    static int m146(int x, int n) { for (int i = 0; i < n; i++) x = (x * 939467139 + 102045878) ^ (x >>> 24); return x; }
    static int m147(int x, int n) { for (int i = 0; i < n; i++) x = (x * 750718059 + 28544785) ^ (x >>> 19); return x; }
    static int m148(int x, int n) { for (int i = 0; i < n; i++) x = (x * 537816731 + 157223135) ^ (x >>> 14); return x; }
    static int m149(int x, int n) { for (int i = 0; i < n; i++) x = (x * 23885695 + 1012897943) ^ (x >>> 16); return x; }
    static int m150(int x, int n) { for (int i = 0; i < n; i++) x = (x * 704290699 + 493343465) ^ (x >>> 27); return x; }
    static int m151(int x, int n) { for (int i = 0; i < n; i++) x = (x * 552124457 + 1023659984) ^ (x >>> 10); return x; }
    static int m152(int x, int n) { for (int i = 0; i < n; i++) x = (x * 342803359 + 588161636) ^ (x >>> 14); return x; }
    static int m153(int x, int n) { for (int i = 0; i < n; i++) x = (x * 576883405 + 385507994) ^ (x >>> 3); return x; }
    static int m154(int x, int n) { for (int i = 0; i < n; i++) x = (x * 503137487 + 509440075) ^ (x >>> 15); return x; }
    static int m155(int x, int n) { for (int i = 0; i < n; i++) x = (x * 316986757 + 1029946427) ^ (x >>> 10); return x; }
    static int m156(int x, int n) { for (int i = 0; i < n; i++) x = (x * 441248721 + 895925145) ^ (x >>> 21); return x; }
    static int m157(int x, int n) { for (int i = 0; i < n; i++) x = (x * 963628465 + 205269760) ^ (x >>> 6); return x; }
    static int m158(int x, int n) { for (int i = 0; i < n; i++) x = (x * 950778537 + 829733551) ^ (x >>> 16); return x; }
    static int m159(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1012055001 + 667117176) ^ (x >>> 3); return x; }
    static int m160(int x, int n) { for (int i = 0; i < n; i++) x = (x * 99482753 + 834441757) ^ (x >>> 25); return x; }
    static int m161(int x, int n) { for (int i = 0; i < n; i++) x = (x * 317989191 + 872519321) ^ (x >>> 12); return x; }
    static int m162(int x, int n) { for (int i = 0; i < n; i++) x = (x * 140750553 + 11189832) ^ (x >>> 14); return x; }
    static int m163(int x, int n) { for (int i = 0; i < n; i++) x = (x * 435930465 + 693284039) ^ (x >>> 16); return x; }
    static int m164(int x, int n) { for (int i = 0; i < n; i++) x = (x * 769602867 + 391784288) ^ (x >>> 25); return x; }
    static int m165(int x, int n) { for (int i = 0; i < n; i++) x = (x * 813395413 + 1014457459) ^ (x >>> 22); return x; }
    static int m166(int x, int n) { for (int i = 0; i < n; i++) x = (x * 383995323 + 873370355) ^ (x >>> 23); return x; }
    static int m167(int x, int n) { for (int i = 0; i < n; i++) x = (x * 343982039 + 966718769) ^ (x >>> 17); return x; }
    static int m168(int x, int n) { for (int i = 0; i < n; i++) x = (x * 81722393 + 759706002) ^ (x >>> 25); return x; }
    static int m169(int x, int n) { for (int i = 0; i < n; i++) x = (x * 814135931 + 27803087) ^ (x >>> 7); return x; }
    static int m170(int x, int n) { for (int i = 0; i < n; i++) x = (x * 437477349 + 641675606) ^ (x >>> 14); return x; }
    static int m171(int x, int n) { for (int i = 0; i < n; i++) x = (x * 109059493 + 670402992) ^ (x >>> 24); return x; }
    static int m172(int x, int n) { for (int i = 0; i < n; i++) x = (x * 262414971 + 220102722) ^ (x >>> 25); return x; }
    static int m173(int x, int n) { for (int i = 0; i < n; i++) x = (x * 839033435 + 704784549) ^ (x >>> 18); return x; }
    static int m174(int x, int n) { for (int i = 0; i < n; i++) x = (x * 806578543 + 201377867) ^ (x >>> 3); return x; }
    static int m175(int x, int n) { for (int i = 0; i < n; i++) x = (x * 107051271 + 921744578) ^ (x >>> 23); return x; }
    static int m176(int x, int n) { for (int i = 0; i < n; i++) x = (x * 664413061 + 1056447023) ^ (x >>> 12); return x; }
    static int m177(int x, int n) { for (int i = 0; i < n; i++) x = (x * 151981497 + 700261739) ^ (x >>> 5); return x; }
    static int m178(int x, int n) { for (int i = 0; i < n; i++) x = (x * 653820555 + 433430515) ^ (x >>> 3); return x; }
    static int m179(int x, int n) { for (int i = 0; i < n; i++) x = (x * 460136023 + 691176975) ^ (x >>> 14); return x; }
    static int m180(int x, int n) { for (int i = 0; i < n; i++) x = (x * 458992595 + 674818159) ^ (x >>> 16); return x; }
    static int m181(int x, int n) { for (int i = 0; i < n; i++) x = (x * 516280111 + 986078710) ^ (x >>> 6); return x; }
    static int m182(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1054310869 + 683075816) ^ (x >>> 23); return x; }
    static int m183(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1008019147 + 765438752) ^ (x >>> 14); return x; }
    static int m184(int x, int n) { for (int i = 0; i < n; i++) x = (x * 581216945 + 872830015) ^ (x >>> 26); return x; }
    static int m185(int x, int n) { for (int i = 0; i < n; i++) x = (x * 420319111 + 570594037) ^ (x >>> 19); return x; }
    static int m186(int x, int n) { for (int i = 0; i < n; i++) x = (x * 248213155 + 921648481) ^ (x >>> 13); return x; }
    static int m187(int x, int n) { for (int i = 0; i < n; i++) x = (x * 832041701 + 172614531) ^ (x >>> 11); return x; }
    static int m188(int x, int n) { for (int i = 0; i < n; i++) x = (x * 38975955 + 521943332) ^ (x >>> 28); return x; }
    static int m189(int x, int n) { for (int i = 0; i < n; i++) x = (x * 511099903 + 760926221) ^ (x >>> 23); return x; }
    static int m190(int x, int n) { for (int i = 0; i < n; i++) x = (x * 638179311 + 452269215) ^ (x >>> 5); return x; }
    static int m191(int x, int n) { for (int i = 0; i < n; i++) x = (x * 264911937 + 1059614617) ^ (x >>> 3); return x; }
    static int m192(int x, int n) { for (int i = 0; i < n; i++) x = (x * 333633061 + 315054319) ^ (x >>> 13); return x; }
    static int m193(int x, int n) { for (int i = 0; i < n; i++) x = (x * 332903189 + 30412274) ^ (x >>> 21); return x; }
    static int m194(int x, int n) { for (int i = 0; i < n; i++) x = (x * 966989495 + 1045149847) ^ (x >>> 19); return x; }
    static int m195(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1063876165 + 908864318) ^ (x >>> 5); return x; }
    static int m196(int x, int n) { for (int i = 0; i < n; i++) x = (x * 342675295 + 939158801) ^ (x >>> 18); return x; }
    static int m197(int x, int n) { for (int i = 0; i < n; i++) x = (x * 407435651 + 502084589) ^ (x >>> 25); return x; }
    static int m198(int x, int n) { for (int i = 0; i < n; i++) x = (x * 471994461 + 1038921) ^ (x >>> 18); return x; }
    static int m199(int x, int n) { for (int i = 0; i < n; i++) x = (x * 1011127013 + 340973346) ^ (x >>> 15); return x; }

    private static int call(int m, int x, int n) {
        switch (m) {
            case 0: return m0(x, n);
            case 1: return m1(x, n);
            case 2: return m2(x, n);
            case 3: return m3(x, n);
            case 4: return m4(x, n);
            case 5: return m5(x, n);
            case 6: return m6(x, n);
            case 7: return m7(x, n);
            case 8: return m8(x, n);
            case 9: return m9(x, n);
            case 10: return m10(x, n);
            case 11: return m11(x, n);
            case 12: return m12(x, n);
            case 13: return m13(x, n);
            case 14: return m14(x, n);
            case 15: return m15(x, n);
            case 16: return m16(x, n);
            case 17: return m17(x, n);
            case 18: return m18(x, n);
            case 19: return m19(x, n);
            case 20: return m20(x, n);
            case 21: return m21(x, n);
            case 22: return m22(x, n);
            case 23: return m23(x, n);
            case 24: return m24(x, n);
            case 25: return m25(x, n);
            case 26: return m26(x, n);
            case 27: return m27(x, n);
            case 28: return m28(x, n);
            case 29: return m29(x, n);
            case 30: return m30(x, n);
            case 31: return m31(x, n);
            case 32: return m32(x, n);
            case 33: return m33(x, n);
            case 34: return m34(x, n);
            case 35: return m35(x, n);
            case 36: return m36(x, n);
            case 37: return m37(x, n);
            case 38: return m38(x, n);
            case 39: return m39(x, n);
            case 40: return m40(x, n);
            case 41: return m41(x, n);
            case 42: return m42(x, n);
            case 43: return m43(x, n);
            case 44: return m44(x, n);
            case 45: return m45(x, n);
            case 46: return m46(x, n);
            case 47: return m47(x, n);
            case 48: return m48(x, n);
            case 49: return m49(x, n);
            case 50: return m50(x, n);
            case 51: return m51(x, n);
            case 52: return m52(x, n);
            case 53: return m53(x, n);
            case 54: return m54(x, n);
            case 55: return m55(x, n);
            case 56: return m56(x, n);
            case 57: return m57(x, n);
            case 58: return m58(x, n);
            case 59: return m59(x, n);
            case 60: return m60(x, n);
            case 61: return m61(x, n);
            case 62: return m62(x, n);
            case 63: return m63(x, n);
            case 64: return m64(x, n);
            case 65: return m65(x, n);
            case 66: return m66(x, n);
            case 67: return m67(x, n);
            case 68: return m68(x, n);
            case 69: return m69(x, n);
            case 70: return m70(x, n);
            case 71: return m71(x, n);
            case 72: return m72(x, n);
            case 73: return m73(x, n);
            case 74: return m74(x, n);
            case 75: return m75(x, n);
            case 76: return m76(x, n);
            case 77: return m77(x, n);
            case 78: return m78(x, n);
            case 79: return m79(x, n);
            case 80: return m80(x, n);
            case 81: return m81(x, n);
            case 82: return m82(x, n);
            case 83: return m83(x, n);
            case 84: return m84(x, n);
            case 85: return m85(x, n);
            case 86: return m86(x, n);
            case 87: return m87(x, n);
            case 88: return m88(x, n);
            case 89: return m89(x, n);
            case 90: return m90(x, n);
            case 91: return m91(x, n);
            case 92: return m92(x, n);
            case 93: return m93(x, n);
            case 94: return m94(x, n);
            case 95: return m95(x, n);
            case 96: return m96(x, n);
            case 97: return m97(x, n);
            case 98: return m98(x, n);
            case 99: return m99(x, n);
            case 100: return m100(x, n);
            case 101: return m101(x, n);
            case 102: return m102(x, n);
            case 103: return m103(x, n);
            case 104: return m104(x, n);
            case 105: return m105(x, n);
            case 106: return m106(x, n);
            case 107: return m107(x, n);
            case 108: return m108(x, n);
            case 109: return m109(x, n);
            case 110: return m110(x, n);
            case 111: return m111(x, n);
            case 112: return m112(x, n);
            case 113: return m113(x, n);
            case 114: return m114(x, n);
            case 115: return m115(x, n);
            case 116: return m116(x, n);
            case 117: return m117(x, n);
            case 118: return m118(x, n);
            case 119: return m119(x, n);
            case 120: return m120(x, n);
            case 121: return m121(x, n);
            case 122: return m122(x, n);
            case 123: return m123(x, n);
            case 124: return m124(x, n);
            case 125: return m125(x, n);
            case 126: return m126(x, n);
            case 127: return m127(x, n);
            case 128: return m128(x, n);
            case 129: return m129(x, n);
            case 130: return m130(x, n);
            case 131: return m131(x, n);
            case 132: return m132(x, n);
            case 133: return m133(x, n);
            case 134: return m134(x, n);
            case 135: return m135(x, n);
            case 136: return m136(x, n);
            case 137: return m137(x, n);
            case 138: return m138(x, n);
            case 139: return m139(x, n);
            case 140: return m140(x, n);
            case 141: return m141(x, n);
            case 142: return m142(x, n);
            case 143: return m143(x, n);
            case 144: return m144(x, n);
            case 145: return m145(x, n);
            case 146: return m146(x, n);
            case 147: return m147(x, n);
            case 148: return m148(x, n);
            case 149: return m149(x, n);
            case 150: return m150(x, n);
            case 151: return m151(x, n);
            case 152: return m152(x, n);
            case 153: return m153(x, n);
            case 154: return m154(x, n);
            case 155: return m155(x, n);
            case 156: return m156(x, n);
            case 157: return m157(x, n);
            case 158: return m158(x, n);
            case 159: return m159(x, n);
            case 160: return m160(x, n);
            case 161: return m161(x, n);
            case 162: return m162(x, n);
            case 163: return m163(x, n);
            case 164: return m164(x, n);
            case 165: return m165(x, n);
            case 166: return m166(x, n);
            case 167: return m167(x, n);
            case 168: return m168(x, n);
            case 169: return m169(x, n);
            case 170: return m170(x, n);
            case 171: return m171(x, n);
            case 172: return m172(x, n);
            case 173: return m173(x, n);
            case 174: return m174(x, n);
            case 175: return m175(x, n);
            case 176: return m176(x, n);
            case 177: return m177(x, n);
            case 178: return m178(x, n);
            case 179: return m179(x, n);
            case 180: return m180(x, n);
            case 181: return m181(x, n);
            case 182: return m182(x, n);
            case 183: return m183(x, n);
            case 184: return m184(x, n);
            case 185: return m185(x, n);
            case 186: return m186(x, n);
            case 187: return m187(x, n);
            case 188: return m188(x, n);
            case 189: return m189(x, n);
            case 190: return m190(x, n);
            case 191: return m191(x, n);
            case 192: return m192(x, n);
            case 193: return m193(x, n);
            case 194: return m194(x, n);
            case 195: return m195(x, n);
            case 196: return m196(x, n);
            case 197: return m197(x, n);
            case 198: return m198(x, n);
            case 199: return m199(x, n);
            default: throw new IllegalArgumentException();
        }
    }

    private static int all(int from) {
        int sum = from;
        for (int turn = 0; turn < TURNS; turn++) for (int m = 0; m < METHODS; m++) sum = sum * 31 + call(m, sum ^ m, LOOPS);
        return sum;
    }

    static String run() throws InterruptedException {
        int[] said = new int[2];
        Thread other = new Thread(() -> said[1] = all(2), "warm 2");
        other.start();
        said[0] = all(1);
        other.join();
        return Integer.toHexString(said[0]) + " " + Integer.toHexString(said[1]);
    }
}

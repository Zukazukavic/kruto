// The entries of `by_hash::ONE_THREAD_LDS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // cascadeshadows_classify: three programs of 1024 x 1 x 1 threads (16 console waves) that
    // count, for each of 25 classes, the lanes of each console wave in it (`v_mbcnt`,
    // `s_ff1_i32_b64 exec`, `s_bcnt1_i32_b64` of a lane mask: the counts cross the halves of a
    // console wave, which the host waves exchange) and write one count per console wave to LDS
    // (dword 32 * class + wave). Between two `s_barrier`s, thread 0 alone (`v_cmp_eq_u32 vcc, 0,
    // v0` on the group's thread number, then `s_and_saveexec_b64` of vcc) turns the counts into
    // running sums in place: a loop over the classes and the waves that reads a dword and writes
    // it back, then writes each class's total at 3200 + 4 * class. Only thread 0 is in that
    // region (one host thread, which sees its own writes in order); the other threads wait at
    // the console's barrier behind it, where the host waves meet. Without the entry the region
    // is "a write and a read inside one region", the program stays at 64 lanes, and a host of
    // 32-lane waves refuses its pipeline (the dispatch is dropped every frame).
    // - CS_CalcRasterClassificationListCounts: the test at 0x278, the region 0xfb4-0x1030 (read
    //   0xff0, writes 0xff8 and 0x1020).
    // - CS_CalcRTClassificationListCounts: the test at 0x268, the region 0xfa4-0x1020 (read
    //   0xfe0, writes 0xfe8 and 0x1010).
    // - CS_WriteRTClassificationResults: the test at 0x264, the region 0xfb0-0x1044 (read 0xff4,
    //   writes 0x100c and 0x1038).
    0xeae3498e6553afa8, // CS_CalcRasterClassificationListCounts
    0x67353810417f6c19, // CS_CalcRTClassificationListCounts
    0x4e9b58cc637d9272, // CS_WriteRTClassificationResults
]

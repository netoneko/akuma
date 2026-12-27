# on the yoga: hipswap FILE CMD...: run CMD with FILE as the HIP library, then put the default back
L=/opt/hip/lib/libamdhip64.so; [ -f $L.default ] || cp $L $L.default
F=$1; shift; cp $F $L.n && mv $L.n $L; "$@"; cp $L.default $L.n && mv $L.n $L; md5sum $L

// Shared Metal/OpenCL shader arithmetic; input multiplication is bounded on host.
inline ulong mulmod(ulong a, ulong b, ulong m) {
    a %= m; b %= m;
    if ((a | b) < 4294967296UL) return (a*b)%m;
    ulong r=0;
    while(b) {
        if(b&1UL) r = a >= m-r ? a-(m-r) : r+a;
        a = a >= m-a ? a-(m-a) : a+a;
        b >>= 1;
    }
    return r;
}
inline ulong powmod(ulong a, ulong e, ulong m) {
    ulong r=1;
    while(e) { if(e&1UL) r=mulmod(r,a,m); a=mulmod(a,a,m); e>>=1; }
    return r;
}
inline bool prime(ulong n) {
    if(n<2) return false;
    const ulong small[12]={2,3,5,7,11,13,17,19,23,29,31,37};
    for(uint i=0;i<12;i++) { if(n==small[i]) return true; if(n%small[i]==0) return false; }
    ulong d=n-1; uint s=0; while((d&1UL)==0) {d>>=1; s++;}
    const ulong bases[7]={2,325,9375,28178,450775,9780504,1795265022};
    for(uint i=0;i<7;i++) {
        ulong a=bases[i]%n; if(a==0) continue;
        ulong x=powmod(a,d,n); if(x==1||x==n-1) continue;
        bool pass=false;
        for(uint j=1;j<s;j++) {x=mulmod(x,x,n);if(x==n-1){pass=true;break;}}
        if(!pass) return false;
    }
    return true;
}
inline uint screen(ulong n, ulong cap) {
    ulong lim=n<cap?n:cap, step=(n&1UL)?2UL:1UL;
    for(ulong k=step;k<=lim;k+=step) if(prime(n*k+1UL)) return 0;
    return 1;
}

// Standalone fixed-size DenseConcat laboratory. No engine checkout or network files needed.
// C++20. Build with -march=x86-64-v3 or -march=x86-64-v4 -mavx512vnni.
#include <immintrin.h>
#include <algorithm>
#include <array>
#include <bit>
#include <cassert>
#include <climits>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <random>
#include <string>
#include <time.h>
#include <vector>

using i8 = int8_t; using u8 = uint8_t; using i16 = int16_t; using u16 = uint16_t;
using i32 = int32_t; using u32 = uint32_t; using u64 = uint64_t;
#define NOINLINE __attribute__((noinline))
#define INL __attribute__((always_inline)) inline
static std::mt19937 rng(91347);
#ifdef __AVX512VNNI__
static const char *isa="vnni";
#else
static const char *isa="avx2";
#endif
enum Mode { partial, repeat, selfrot, cross, crossrot, signrot, full, nmodes };
static const char *name[]={"partial","repeat","selfrot","cross","crossrot","signrot","full"};
constexpr int W=256;
template<int N> struct alignas(64) Position {
    // Each FT is [2][N/2]. T is stored as [2][256] for all T512 modes.
    alignas(64) i16 p[2][2][N/2];
    alignas(64) i16 t[2][2][256];
    alignas(64) i16 tfull[2][2][N/2];
    void randomize(bool adversarial=false) {
        auto val=[&](int base, int spread){return adversarial?i16(rng()):i16(base+int(rng()%spread)-spread/2);};
        for(int s=0;s<2;s++) for(int h=0;h<2;h++) {
            for(int i=0;i<N/2;i++) {
                p[s][h][i]=val(50,384);
                tfull[s][h][i]=val(0,178);
                if(i<256) t[s][h][i]=tfull[s][h][i];
            }
        }
    }
};

template<int N,int O> struct alignas(64) Aff {
    // Each matrix is stored also in an independent natural layout for reference.
    alignas(64) i8 dense[O][N];
    alignas(64) i8 w[N/4][O][4];
    alignas(64) i32 bias[O];
    void randomize(bool adversarial=false){
        for(int k=0;k<O;k++) {
            bias[k]=adversarial?i32(rng()):int(rng()%2501)-1250;
            for(int i=0;i<N;i++) dense[k][i]=w[i/4][k][i%4]=adversarial?i8(rng()):i8(int(rng()%17)-8);
        }
    }
    void ref(const u8 *x,i32 *y) const {
        for(int k=0;k<O;k++) {
            u32 sum=bias[k];
            for(int i=0;i<N;i++)sum+=u32(int(x[i])*int(dense[k][i]));
            y[k]=std::bit_cast<i32>(sum);
        }
    }
    INL void simd(const u8 *x,i32 *y) const {
        static_assert(O%16==0);
        #ifdef __AVX512VNNI__
        __m512i s[O/16];
        #pragma GCC unroll 4
        for(int k=0;k<O/16;k++)s[k]=_mm512_load_si512(bias+16*k);
        for(int i=0;i<N/4;i++){
            int chunk;std::memcpy(&chunk,x+i*4,4);auto v=_mm512_set1_epi32(chunk);
            #pragma GCC unroll 4
            for(int k=0;k<O/16;k++) s[k]=_mm512_dpbusd_epi32(s[k],v,_mm512_load_si512(w[i]+16*k));
        }
        #pragma GCC unroll 4
        for(int k=0;k<O/16;k++)_mm512_storeu_si512(y+16*k,s[k]);
        #else
        __m256i s[O/8];
        const auto ones=_mm256_set1_epi16(1);
        #pragma GCC unroll 8
        for(int k=0;k<O/8;k++)s[k]=_mm256_load_si256((const __m256i*)(bias+k*8));
        for(int i=0;i<N/4;i++) {
            int chunk;std::memcpy(&chunk,x+i*4,4);auto v=_mm256_set1_epi32(chunk);
            #pragma GCC unroll 8
            for(int k=0;k<O/8;k++) {
                auto v16=_mm256_maddubs_epi16(v,_mm256_load_si256((const __m256i*)(w[i]+8*k)));
                s[k]=_mm256_add_epi32(s[k],_mm256_madd_epi16(v16,ones));
            }
        }
        #pragma GCC unroll 8
        for(int k=0;k<O/8;k++)_mm256_storeu_si256((__m256i*)(y+k*8),s[k]);
        #endif
    }
};
struct alignas(64) Tail {
    Aff<32,64> fc1; Aff<160,1> fc2;
    void randomize(bool adv=false){fc1.randomize(adv);fc2.randomize(adv);}
};
template<int N> struct alignas(64) Bucket {
    Aff<N,16> fc0;
    Tail tail;
    alignas(64) i8 packed[N/64][4][4][4][4][4];
    void randomize(bool adv=false) {
        fc0.randomize(adv);tail.randomize(adv);
        for(int i=0;i<N/64;i++)for(int g=0;g<4;g++)for(int j=0;j<4;j++)
        for(int lane=0;lane<4;lane++)for(int o=0;o<4;o++)for(int q=0;q<4;q++)
            packed[i][g][j][lane][o][q] = fc0.dense[4*g+o][64*i+32*(j/2)+8*lane+(j%2)*4+q];
    }
};

template<int O> INL void pair_wide(const i32* __restrict x, u8* __restrict o) {
    for(int i=0;i<O;i++){
        int64_t z=x[i]; o[i]=std::min<int64_t>((z*z)>>19,127); o[O+i]=std::clamp(x[i]>>6,0,127);
    }
}
template<int O> INL void pair_i32(const i32* __restrict x, u8* __restrict o){
    for(int i=0;i<O;i++){
        i32 z=std::clamp(x[i],-8192,8192);
        o[i]=std::min((z*z)>>19,127);o[O+i]=std::clamp(z>>6,0,127);
    }
}
template<int O> INL void pair_hi(const i32* x,u8* o){
    static_assert(O==16||O==64);
    #ifdef __AVX512VNNI__
    if constexpr(O==64){
        auto pq=[&](int j){return _mm512_packs_epi32(_mm512_loadu_si512(x+j),_mm512_loadu_si512(x+j+16));};
        auto s=[](__m512i a){return _mm512_srli_epi16(_mm512_mulhi_epi16(a,a),3);};
        auto c=[](__m512i a){return _mm512_max_epi16(_mm512_setzero_si512(),_mm512_srai_epi16(a,6));};
        auto a=pq(0),b=pq(32); auto sh=_mm512_setr_epi32(0,4,8,12,1,5,9,13,2,6,10,14,3,7,11,15);
        _mm512_storeu_si512(o,_mm512_permutexvar_epi32(sh,_mm512_packs_epi16(s(a),s(b))));
        _mm512_storeu_si512(o+64,_mm512_permutexvar_epi32(sh,_mm512_packs_epi16(c(a),c(b))));
        return;
    }
    #endif
    auto pq=[&](int j){return _mm256_packs_epi32(_mm256_loadu_si256((const __m256i*)(x+j)),_mm256_loadu_si256((const __m256i*)(x+j+8)));};
    auto s=[](__m256i a){return _mm256_srli_epi16(_mm256_mulhi_epi16(a,a),3);};
    auto c=[](__m256i a){return _mm256_max_epi16(_mm256_setzero_si256(),_mm256_srai_epi16(a,6));};
    auto pack=[](__m256i a,__m256i b){return _mm256_permutevar8x32_epi32(_mm256_packs_epi16(a,b),_mm256_setr_epi32(0,4,1,5,2,6,3,7));};
    if constexpr(O==16){
        auto z=pq(0);_mm256_storeu_si256((__m256i*)o,pack(s(z),c(z)));
    } else {
        #pragma GCC unroll 2
        for(int i=0;i<64;i+=32){
            auto a=pq(i),b=pq(i+16);
            _mm256_storeu_si256((__m256i*)(o+i),pack(s(a),s(b)));
            _mm256_storeu_si256((__m256i*)(o+64+i),pack(c(a),c(b)));
        }
    }
}
template<int O,int method> INL void pair_fn(const i32 *v,u8 *out){
    if constexpr(method==0)pair_wide<O>(v,out);
    if constexpr(method==1)pair_i32<O>(v,out);
    if constexpr(method==2)pair_hi<O>(v,out);
}
INL i32 finish(const Tail &h,const u8 *x,const i32 *z){
    auto sum=_mm256_setzero_si256();
    #pragma GCC unroll 5
    for(int j=0;j<160;j+=32) {
        auto a=_mm256_load_si256((const __m256i*)(x+j));
        auto b=_mm256_load_si256((const __m256i*)(h.fc2.dense[0]+j));
        #ifdef __AVX512VNNI__
        sum=_mm256_dpbusd_epi32(sum,a,b);
        #else
        sum=_mm256_add_epi32(sum,_mm256_madd_epi16(_mm256_maddubs_epi16(a,b),_mm256_set1_epi16(1)));
        #endif
    }
    auto s=_mm_add_epi32(_mm256_castsi256_si128(sum),_mm256_extracti128_si256(sum,1));
    s=_mm_add_epi32(s,_mm_shuffle_epi32(s,0x4e));s=_mm_add_epi32(s,_mm_shuffle_epi32(s,0xb1));
    return std::bit_cast<i32>(u32(_mm_cvtsi128_si32(s))+u32(h.fc2.bias[0])+u32(z[14])-u32(z[15]));
}
template<int method> INL i32 eval_tail(const i32 *z,const Tail &h){
    alignas(64) u8 c[160];alignas(64) i32 y[64];
    pair_fn<16,method>(z,c); h.fc1.simd(c,y); pair_fn<64,method>(y,c+32);return finish(h,c,z);
}
NOINLINE i32 tail_ref(const i32 *z,const Tail &h){
    u8 c[160];i32 y[64],o;
    pair_wide<16>(z,c); h.fc1.ref(c,y); pair_wide<64>(y,c+32); h.fc2.ref(c,&o);
    return std::bit_cast<i32>(u32(o)+u32(z[14])-u32(z[15]));
}

template<int N> NOINLINE void reference(const Position<N>&p,const Bucket<N>&b, Mode m,i32 *z){
    u8 v[N];
    for(int s=0;s<2;s++)for(int j=0;j<N/2;j++){
        int g=j/256, i=j%256;
        int a=0,c=0;
        switch(m){
            case partial: if(!g){a=p.t[s][0][i]; c=p.t[s][1][i];} break;
            case repeat: a=p.t[s][0][i];c=p.t[s][1][i];break;
            case selfrot: a=p.t[s][0][i];c=p.t[s][1][(i+64*g)%256];break;
            case cross: a=p.t[s^(g==1)][0][i];c=p.t[s^(g!=0)][1][i];break;
            case crossrot: a=p.t[s^(g==1)][0][i];c=p.t[s^(g!=0)][1][(i+64*g)%256];break;
            case signrot: a=p.t[s][0][i]*(g==1?-1:1);c=p.t[s][1][(i+64*g)%256]*(g==2?-1:1);break;
            case full:a=p.tfull[s][0][j];c=p.tfull[s][1][j];break;
            default:std::abort();
        }
        int l=std::clamp<int>(i16(int(p.p[s][0][j])+a),0,255);
        int r=std::clamp<int>(i16(int(p.p[s][1][j])+c),0,255);
        v[s*N/2+j]=(l*r)>>9;
    }
    b.fc0.ref(v,z);
}
#ifdef __AVX512VNNI__
using Vec=__m512i;
constexpr int B=32;
INL Vec load16(const i16*p){return _mm512_load_si512(p);}
INL Vec add16(Vec x,Vec y){return _mm512_add_epi16(x,y);}
INL Vec sub16(Vec x,Vec y){return _mm512_sub_epi16(x,y);}
INL Vec clip(Vec x){return _mm512_min_epi16(_mm512_max_epi16(x,_mm512_setzero_si512()),_mm512_set1_epi16(255));}
INL Vec product(Vec x,Vec y){return _mm512_srli_epi16(_mm512_mullo_epi16(clip(x),clip(y)),9);}
#else
using Vec=__m256i;
constexpr int B=16;
INL Vec load16(const i16*p){return _mm256_load_si256((const __m256i*)p);}
INL Vec add16(Vec x,Vec y){return _mm256_add_epi16(x,y);}
INL Vec sub16(Vec x,Vec y){return _mm256_sub_epi16(x,y);}
INL Vec clip(Vec x){return _mm256_min_epi16(_mm256_max_epi16(x,_mm256_setzero_si256()),_mm256_set1_epi16(255));}
INL Vec product(Vec x,Vec y){return _mm256_srli_epi16(_mm256_mullo_epi16(clip(x),clip(y)),9);}
#endif

template<int N,Mode m,int g> INL Vec transform(const Position<N>&p,int s,int start){
    auto part=[&](int i){
        const int j=256*g+i;
        Vec a=load16(p.p[s][0]+j),b=load16(p.p[s][1]+j);
        if constexpr(m==full){a=add16(a,load16(p.tfull[s][0]+j));b=add16(b,load16(p.tfull[s][1]+j));}
        else if constexpr(m!=partial || g==0){
            constexpr int l=(m==cross||m==crossrot)&&g==1;
            constexpr int r=(m==cross||m==crossrot)&&g!=0;
            constexpr int shift=(m==crossrot||m==selfrot||m==signrot)?64*g:0;
            Vec x=load16(p.t[s^l][0]+i),y=load16(p.t[s^r][1]+((i+shift)&255));
            if constexpr(m==signrot&&g==1)a=sub16(a,x);else a=add16(a,x);
            if constexpr(m==signrot&&g==2)b=sub16(b,y);else b=add16(b,y);
        }
        return product(a,b);
    };
    #ifdef __AVX512VNNI__
    return _mm512_packus_epi16(part(start),part(start+32));
    #else
    return _mm256_permute4x64_epi64(_mm256_packus_epi16(part(start),part(start+16)),0xd8);
    #endif
}
#ifdef __AVX512VNNI__
struct Fc0State {
    __m512i sums[4][4]{};
    INL void step(Vec x,const i8 *w) {
        const Vec vx[4]={_mm512_shuffle_epi32(x,(_MM_PERM_ENUM)0),_mm512_shuffle_epi32(x,(_MM_PERM_ENUM)0x55),
                        _mm512_shuffle_epi32(x,(_MM_PERM_ENUM)0xaa),_mm512_shuffle_epi32(x,(_MM_PERM_ENUM)0xff)};
        #pragma GCC unroll 4
        for(int k=0;k<4;k++) {
            #pragma GCC unroll 4
            for(int j=0;j<4;j++){
                auto wk=_mm512_load_si512(w+(4*k+j)*64);
                asm("vpdpbusd %2,%1,%0" : "+v"(sums[k][j]) : "v"(vx[j]),"v"(wk));
            }
        }
    }
    INL void finish(const i32 *bias,i32 *z){
        #pragma GCC unroll 4
        for(int k=0;k<4;k++) {
            auto x=_mm512_add_epi32(_mm512_add_epi32(sums[k][0],sums[k][1]),_mm512_add_epi32(sums[k][2],sums[k][3]));
            auto y=_mm256_add_epi32(_mm512_castsi512_si256(x),_mm512_extracti64x4_epi64(x,1));
            auto q=_mm_add_epi32(_mm256_castsi256_si128(y),_mm256_extracti128_si256(y,1));
            _mm_storeu_si128((__m128i*)(z+4*k),_mm_add_epi32(q,_mm_loadu_si128((const __m128i*)(bias+4*k))));
        }
    }
};
#endif
template<int N,Mode m> INL void fc0_kernel(const Position<N> &p,const Bucket<N> &b,i32 *z){
    #ifdef __AVX512VNNI__
    Fc0State state;
    #else
    alignas(64) u8 v[N];
    #endif
    auto bank=[&]<int g>(int s){
        #pragma GCC unroll 1
        for(int i=0;i<256;i+=2*B){
            const int offset=s*(N/2)+g*256+i;
            auto x=transform<N,m,g>(p,s,i);
            #ifdef __AVX512VNNI__
            state.step(x,reinterpret_cast<const i8*>(&b.packed[offset/64]));
            #else
            _mm256_store_si256((__m256i*)(v+offset),x);
            #endif
        }
    };
    #pragma GCC unroll 1
    for(int s=0;s<2;s++){
        bank.template operator()<0>(s);bank.template operator()<1>(s);
        if constexpr(N==1536)bank.template operator()<2>(s);
    }
    #ifdef __AVX512VNNI__
    state.finish(b.fc0.bias,z);
    #else
    b.fc0.simd(v,z);
    #endif
}
template<int N,Mode m,int act> NOINLINE i32 eval(const Position<N> &p,const Bucket<N> &b){
    alignas(64) i32 z[16];fc0_kernel<N,m>(p,b,z);return eval_tail<act>(z,b.tail);
}
template<int N, Mode m> void check(const Position<N>&p,const Bucket<N>&b,int trial){
    i32 expected[16],actual[16];
    reference(p,b,m,expected);fc0_kernel<N,m>(p,b,actual);
    auto out=tail_ref(expected,b.tail);
    if(std::memcmp(expected,actual,sizeof expected)!=0 || out!=eval<N,m,2>(p,b)){
        std::fprintf(stderr,"Mismatch %s N=%d trial=%d\n",name[m],N,trial);std::abort();
    }
}

NOINLINE u64 cpu_ns(){
    timespec t{};clock_gettime(CLOCK_THREAD_CPUTIME_ID,&t);
    return u64(t.tv_sec)*1000000000ull+t.tv_nsec;
}
template<int method> NOINLINE i32 tail_call(const i32 *z,const Tail &h){return eval_tail<method>(z,h);}
void check_pair(){
    alignas(64) i32 x[64]; u8 y[128],z[128];
    for (i32 j=-65536; j<65536; j+=64){
        for(int i=0;i<64;i++)x[i]=j+i;
        pair_wide<64>(x,y);pair_hi<64>(x,z);assert(!std::memcmp(y,z,128));
        for(int i=0;i<4;i++){pair_wide<16>(x+16*i,y);pair_hi<16>(x+16*i,z); assert(!std::memcmp(y,z,32));}
    }
    for(int i=0;i<64;i++)x[i]=i&1?INT_MAX-i:INT_MIN+i;
    pair_wide<64>(x,y);pair_hi<64>(x,z);assert(!std::memcmp(y,z,128));
}
template<int N> void run(int rounds,int loops){
    std::vector<Position<N>> p(64);
    std::vector<Bucket<N>> b(16);
    for(int i=0;i<128;i++) {
        auto &q=p[i%64];auto &h=b[i%16];
        bool extreme=(i<64);q.randomize(extreme);if(i<16||(i>=64&&i<80))h.randomize(extreme);
        check<N,partial>(q,h,i);check<N,repeat>(q,h,i);check<N,selfrot>(q,h,i);
        check<N,cross>(q,h,i);check<N,crossrot>(q,h,i);check<N,signrot>(q,h,i);check<N,full>(q,h,i);
    }
    std::fprintf(stderr,"%s N=%d checked 896 FC0 vectors and outputs\n",isa,N);
    using F=i32(*)(const Position<N>&,const Bucket<N>&);
    const F fs[]={eval<N,partial,2>,eval<N,repeat,2>,eval<N,selfrot,2>,eval<N,cross,2>,eval<N,crossrot,2>,eval<N,signrot,2>,eval<N,full,2>,eval<N,partial,0>,eval<N,partial,1>};
    const char *labels[]={"partial","repeat","selfrot","cross","crossrot","signrot","full","wide","clip32"};
    using T=i32(*)(const i32*,const Tail&);
    const T ts[]={tail_call<0>,tail_call<1>,tail_call<2>};
    const char *tlabels[]={"wide","clip32","mulhi"};
    alignas(64) i32 z[64][16];
    for(int i=0;i<64;i++) reference(p[i],b[i/4],partial,z[i]);
    // Validate that all three post-FC0 heads agree on identical state.
    for(int i=0;i<64;i++) for(auto f:ts) assert(f(z[i],b[i/4].tail)==tail_ref(z[i],b[i/4].tail));
    for(int mode=0;mode<2;mode++){
        for(int r=-1;r<rounds;r++){
            std::array<int,12> order{0,1,2,3,4,5,6,7,8,9,10,11};
            std::shuffle(order.begin(),order.end(),rng);
            for(int j:order) {
                u32 sum=0;auto start=cpu_ns();
                if(j<9){
                    auto f=fs[j];
                    for(int i=0;i<loops;i++){
                        int k=mode?i&63:0;
                        sum+=u32(f(p[k],b[k/4]));
                        asm volatile("" : "+r"(sum) : : "memory");
                    }
                }else {
                    auto f=ts[j-9];
                    for(int i=0;i<loops;i++){
                        int k=mode?i&63:0;
                        sum+=u32(f(z[k],b[k/4].tail));
                        asm volatile("" : "+r"(sum) : : "memory");
                    }
                }
                auto dt=cpu_ns()-start;
                if(r>=0)std::printf("%s,%d,%s,%d,%s,%s,%d,%.4f,%u\n",isa,N,mode?"rotate":"hot",r,j<9?"forward":"tail",j<9?labels[j]:tlabels[j-9],loops,double(dt)/loops,sum);
            }
            std::fflush(stdout);
        }
    }
}
int main(int argc,char**argv){
    int rounds=argc>=2?std::atoi(argv[1]):9;
    int loops=argc>=3?std::atoi(argv[2]):4096;
    std::puts("isa,ft,cache,round,part,variant,n,ns,checksum");
    check_pair();
    run<1024>(rounds,loops);run<1536>(rounds,loops);
}

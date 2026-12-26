// Full の双方向の和を符号付き9bitで保つ。実験専用の自己検査。
#include <cassert>
#include <cstdio>
#include <cstdint>
#include <immintrin.h>
#include <vector>
using namespace std;
using U=uint32_t;
using B=uint8_t;
struct Edge {B a,x,f,d,y,t,h0,h1;};
template<class T> vector<T> load(const char* filename){
    FILE *fp=fopen(filename,"rb");assert(fp);
    fseek(fp,0,SEEK_END);long n=ftell(fp);rewind(fp);assert(n%sizeof(T)==0);
    vector<T> result(n/sizeof(T));assert(fread(result.data(),1,n,fp)==size_t(n));fclose(fp);
    return result;
}
constexpr int W=512;
using Acc=uint16_t[W];
struct Packed {
    B low[W];
    U negative[W/32];
    void set(int i,int val){
        assert(val>=-256&&val<=254);
        low[i]=B(val);
        if(i%32==0)negative[i/32]=0;
        negative[i/32]|=U(val<0)<<(i%32);
    }
    template<bool Add> __attribute__((noinline)) void apply(Acc& acc) const {
        for(int i=0;i<W;i+=32){
#ifdef __AVX512BW__
            auto x=_mm512_cvtepu8_epi16(_mm256_loadu_si256((const __m256i*)(low+i)));
            auto decoded=_mm512_mask_add_epi16(x,negative[i/32],x,_mm512_set1_epi16(-256));
            auto old=_mm512_loadu_si512(acc+i);
            _mm512_storeu_si512(acc+i,Add?_mm512_add_epi16(old,decoded):_mm512_sub_epi16(old,decoded));
#else
            for(int k=i;k<i+32;k+=16){
                auto x=_mm256_cvtepu8_epi16(_mm_loadu_si128((const __m128i*)(low+k)));
                auto lanes=_mm256_setr_epi16(1,2,4,8,16,32,64,128,256,512,1024,2048,4096,8192,16384,-32768);
                auto bits=_mm256_set1_epi16(int16_t(negative[k/32]>>(k%32)));
                auto flags=_mm256_cmpeq_epi16(_mm256_and_si256(lanes,bits),lanes);
                auto decoded=_mm256_or_si256(x,_mm256_slli_epi16(flags,8));
                auto old=_mm256_loadu_si256((const __m256i*)(acc+k));
                _mm256_storeu_si256((__m256i*)(acc+k),Add?_mm256_add_epi16(old,decoded):_mm256_sub_epi16(old,decoded));
            }
#endif
        }
    }
};
static_assert(sizeof(Packed)==576);
static inline int weight(U row,int col){
    U x=(row+1)*2718281u^U(col+1)*314159u;
    x^=x>>17;x*=0xed5ad4bbu;x^=x>>11;
    return int(x&255)-128;
}
template<class T> vector<U> invert(const vector<T>& perm){
    vector<U> inv(perm.size());
    for(U i=0;i<perm.size();i++)inv[perm[i]]=i;
    return inv;
}
int main(){
    int overflow=0;
    for(int b=0;b<65536;b+=W){
        Packed p;
        Acc test{};
        for(int j=0;j<W;j++){
            int x=(b+j)/256-128,y=(b+j)%256-128;
            p.set(j,x+y);overflow+=x+y < -128 || x+y > 127;
        }
        p.apply<true>(test);
        for(int j=0;j<W;j++)assert(int16_t(test[j])==(b+j)/256+(b+j)%256-256);
        p.apply<false>(test);
        for(auto x:test)assert(x==0);
    }
    auto fold=load<U>("data/fold.u32");
    auto inv=invert(load<U>("data/full.perm"));
    vector<U> mate(inv.size(),UINT32_MAX);
    vector<bool> skip(inv.size());
    for(U i=0;i<fold.size();i+=2){
        U off=fold[i],on=fold[i+1];assert(!skip[off]&&mate[on]==UINT32_MAX);
        mate[on]=off;skip[off]=true;
    }
    auto trace=load<Edge>("data/trace.bin");
    auto lut=load<uint16_t>("data/full.u16");
    Acc orig[2]{},newer[2]{};
    int merged=0,dropped=0;
    vector<int> balance(inv.size());
    for(auto e:trace){
        U f=e.a?80-e.f:e.f,t=e.a?80-e.t:e.t;
        U tag=lut[(e.x*81+f)*81+t],u=tag&32767,p=u<5792;
        U slot=(e.a^e.d)*9+e.y;
        U base=2*(u*18+(slot<<p));
        for(U color:{0,1}){
            U hm=color?e.h1:e.h0;
            U id=inv[base+2*((tag>>15)^(hm&p))+(e.a^color)];
            for(int j=0;j<W;j++)orig[color][j]+=weight(id,j);
            if(skip[id]){dropped++;balance[id]++;continue;}
            if(mate[id]==UINT32_MAX){
                for(int j=0;j<W;j++)newer[color][j]+=weight(id,j);
            }else{
                merged++;balance[mate[id]]--;
                Packed row;
                for(int j=0;j<W;j++)row.set(j,weight(id,j)+weight(mate[id],j));
                row.apply<true>(newer[color]);
            }
        }
    }
    for(auto n:balance)assert(!n);
    for(int c:{0,1})for(int j=0;j<W;j++)assert(orig[c][j]==newer[c][j]);
    printf("i8 pairs=65536 out_of_i8=%d packed=%zu bytes W=%d trace_dual=%zu merged_rows=%d dropped_rows=%d exact=yes\n",overflow,sizeof(Packed),W,trace.size(),merged,dropped);
}

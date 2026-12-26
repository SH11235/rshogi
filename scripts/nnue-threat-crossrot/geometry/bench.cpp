// 推論コードの費用を分離するためのモデル。実エンジンの NPS ではない。
#include <algorithm>
#include <array>
#include <cassert>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <fstream>
#include <immintrin.h>
#include <random>
#include <string>
#include <vector>
using namespace std;
using U8=uint8_t;using U16=uint16_t;using U32=uint32_t;
struct Edge {U8 a,x,f,d,y,t,h0,h1;};
struct Pair{U32 p,q; bool operator==(const Pair&)const=default;};
static_assert(sizeof(Edge)==8 && sizeof(Pair)==8);
template<class T> vector<T> readv(const string& name){
    ifstream in("data/"+name,ios::binary|ios::ate);assert(in);
    size_t n=in.tellg();assert(n%sizeof(T)==0);vector<T> v(n/sizeof(T));in.seekg(0);in.read((char*)v.data(),n);assert(in);return v;
}
static inline double now(){
    timespec t{};clock_gettime(CLOCK_THREAD_CPUTIME_ID,&t);return t.tv_sec+t.tv_nsec*1e-9;
}
template<class T> static inline void escape(const T& v){asm volatile(""::"g"(&v):"memory");}
static U16 O[14][81][81];
static U32 P[2][2][9][2][9];
static U8 N[2][2][81],K[81];
static inline int pat(int x,int a){return x+((a&&x<5)?9:0);}
static inline bool excluded(int x,int y,int z){
    return (x==0&&(y==4||y>=6))||(x==1&&(y==6||y==8))||((x==3||x==4)&&y>=7)
         ||(x==5&&y==7)||(x==6&&y==8)||(z&&x==0&&(y==1||y==3));
}
static void init(){
    auto geo=readv<U16>("geoid.u16");
    memset(O,0xff,sizeof(O));memset(P,0xff,sizeof(P));
    for(int f=0;f<81;f++) {
        K[f]=abs(f/9-4)*5+abs(f%9-4);
        for(int a=0;a<2;a++){
            int z=a?80-f:f;
            N[a][0][f]=z;N[a][1][f]=9*(8-z/9)+z%9;
        }
    }
    for(int m=0;m<2;m++){
        int row=0;
        for(int a=0;a<2;a++)for(int x=0;x<9;x++){
            int off=0;
            for(int f=0;f<81;f++)for(int t=0;t<81;t++)
                if(geo[(x*81+N[a][0][f])*81+N[a][0][t]]!=65535)O[pat(x,a)][f][t]=off++;
            for(int d=0;d<2;d++)for(int y=0;y<9;y++){
                if(m&&excluded(x,y,a^d))continue;
                P[m][a][x][d][y]=row;row+=off;
            }
        }
        assert(row==(m?198288:216720));
    }
}
struct Group{int first,end;};
static vector<Group> group(const vector<Edge>& es){
    vector<Group> ret;
    for(int i=0;i<(int)es.size();){
        auto& x=es[i];int j=i+1;
        while(j<(int)es.size()&&!memcmp(&x,&es[j],3)&&x.h0==es[j].h0&&x.h1==es[j].h1)++j;
        ret.push_back({i,j});i=j;
    }
    return ret;
}
struct Layout{
    vector<U16> flat0=readv<U16>("full.u16"),delta0=readv<U16>("full.compact.u16"),base=readv<U16>("source.u16");
    vector<U8> slot=readv<U8>("delta.u8");
    vector<U32> flat=readv<U32>("exact.flat"),delta=readv<U32>("exact.delta");
    vector<U32> fullmap=readv<U32>("full.perm"),exactmap=readv<U32>("exact.perm");
};
template<int Mode> __attribute__((noinline))
int legacy(const vector<Edge>& es,const vector<Group>& groups,Pair* dst){
    int k=0;
    for(auto g:groups){
        auto [a,x,f,d0,y0,t0,h0,h1]=es[g.first];
        auto n0=N[0][Mode==7?0:h0],n1=N[1][Mode==7?0:h1];
        auto p0=P[Mode!=0][a][x],p1=P[Mode!=0][a^1][x];
        auto o0=O[pat(x,a)][n0[f]],o1=O[pat(x,a^1)][n1[f]];
        for(int j=g.first;j<g.end;j++){
            auto&e=es[j];int d=e.d,y=e.y,t=e.t;
            if(Mode&&(x<y||(x==y&&K[f]<K[t]))&&O[pat(y,d)][t][f]!=65535)continue;
            U32 b=p0[d][y],w=p1[d^1][y];
            if(Mode&&(b==UINT32_MAX||w==UINT32_MAX))continue;
            dst[k++]={b+o0[n0[t]],w+o1[n1[t]]};
        }
    }
    return k;
}
template<int Mode,bool Small> __attribute__((noinline))
int orbit(const Layout& l,const vector<Edge>& es,const vector<Group>& groups,Pair* dst){
    int k=0;
    for(auto g:groups){
        auto [a,x,f,d0,y0,t0,h0,h1]=es[g.first];
        auto n=N[a][0];const int u=n[f],r=x*81+u;
        const int base=Small?l.base[r]:r*81;
        auto delta=l.slot.data()+x*161+80-u;
        for(int j=g.first;j<g.end;j++){
            auto&e=es[j];U32 bit=(a^e.d)*9+e.y;
            int v=n[e.t];
            U32 i=base+(Small?delta[v]:v);
            U32 paired,mirror,prefix,rank;
            if(!Mode){
                U32 tag=Small?l.delta0[i]:l.flat0[i];
                mirror=tag>>15;
                U32 p=tag&0x7fff;
                paired=p<5792;prefix=p*18;rank=bit;
            }else {
                U32 tag=Small?l.delta[i]:l.flat[i];
                U32 mask=(tag&16383)|((tag&0x1e0)<<9);
                U32 sel=1u<<bit;
                if(!(sel&mask))continue;
                rank=__builtin_popcount(mask&(sel-1));
                mirror=tag>>31;prefix=(tag>>14)&0x1ffff;paired=prefix<86104;
            }
            U32 row=2*(prefix+(rank<<paired))+a+2*(mirror^((Mode==7?0:h0)&paired));
            dst[k++]={row,row^1u^(((Mode==7?0u:h0^h1)&paired)<<1)};
        }
    }
    return k;
}
template<int M> void indexbench(Layout& l,vector<Edge>& es,string name){
    auto gs=group(es);
    vector<Pair> old(es.size()),out(es.size());
    int kept=legacy<M>(es,gs,old.data()); old.resize(kept);
    auto& map=M?l.exactmap:l.fullmap;
    auto call=[&](int k){
        if(k==0)return legacy<M>(es,gs,out.data());
        if(k==1)return orbit<M,false>(l,es,gs,out.data());
        return orbit<M,true>(l,es,gs,out.data());
    };
    for(int k:{1,2}){
        assert(call(k)==kept);
        for(int i=0;i<kept;i++)assert(out[i].p==map[old[i].p]&&out[i].q==map[old[i].q]);
    }
    int diff=0,n3=0,adjorig=0;
    for(auto p:old){
        auto a=map[p.p],b=map[p.q];assert((a^b)==1||(a^b)==3);
        diff+=(a^b)==3;n3+=abs(int(a)-int(b))==3;adjorig+=abs(int(p.p)-int(p.q))==1;
    }
    int reps=max(1,int(450000/es.size()));
    array<vector<double>,3> samples;
    for(int j=0;j<9;j++)for(int z=0;z<3;z++){
        int k=(z+j)%3;
        double t=now();for(int r=0;r<reps;r++){int n=call(k);escape(n);escape(out);}
        samples[k].push_back((now()-t)*1e9/(reps*es.size()));
    }
    printf("idx %-6s ID%d input %zu kept %d src %zu xor3 %d gap3 %d old_adj %d (old/flat/delta ns):",name.c_str(),M,es.size(),kept,gs.size(),diff,n3,adjorig);
    for(auto&v:samples){sort(v.begin(),v.end());printf(" %.2f[%.2f..%.2f]",v[4],v[2],v[6]);}puts("");fflush(stdout);
}
using Vec=vector<int8_t>;
template<int W> __attribute__((noinline)) void adds(const Vec& w,const vector<Pair>& indices,U16* b,U16* a){
    for(auto id:indices){
        auto bp=w.data()+(size_t)id.p*W;
        auto ap=w.data()+(size_t)id.q*W;
        for(int i=0;i<W;i+=32){
#ifdef __AVX512BW__
            auto x=_mm512_loadu_si512(b+i),y=_mm512_loadu_si512(a+i);
            auto p=_mm512_cvtepi8_epi16(_mm256_loadu_si256((const __m256i*)(bp+i)));
            auto q=_mm512_cvtepi8_epi16(_mm256_loadu_si256((const __m256i*)(ap+i)));
            _mm512_storeu_si512(b+i,_mm512_add_epi16(x,p));
            _mm512_storeu_si512(a+i,_mm512_add_epi16(y,q));
#else
            for(int k=i;k<i+32;k+=16){
                auto x=_mm256_loadu_si256((const __m256i*)(b+k)),y=_mm256_loadu_si256((const __m256i*)(a+k));
                auto p=_mm256_cvtepi8_epi16(_mm_loadu_si128((const __m128i*)(bp+k)));
                auto q=_mm256_cvtepi8_epi16(_mm_loadu_si128((const __m128i*)(ap+k)));
                _mm256_storeu_si256((__m256i*)(b+k),_mm256_add_epi16(x,p));
                _mm256_storeu_si256((__m256i*)(a+k),_mm256_add_epi16(y,q));
            }
#endif
        }
    }
}
template<int M,int W> void wtbench(Layout& l,vector<Edge>& es,string name){
    auto gs=group(es);
    vector<Pair> orig(es.size()),paired(es.size());
    orig.resize(legacy<M>(es,gs,orig.data()));
    paired.resize(orbit<M,false>(l,es,gs,paired.data()));
    auto& map=M?l.exactmap:l.fullmap;
    Vec old(map.size()*W), packed((M?178784:216720)*W);
    // 重みの中身はテスト用。物理ページを全て確保。
    for(size_t i=0;i<map.size();i++){
        for(int j=0;j<W;j++)old[i*W+j]=(int8_t)(i*187+j*31);
        if(map[i]!=UINT32_MAX)memcpy(packed.data()+map[i]*W,old.data()+i*W,W);
    }
    array<vector<double>,2> samples;
    int reps=max(1,int(16e6/(2*orig.size()*W)));
    for(int j=0;j<7;j++){
        alignas(64) U16 acc[2][2][W]={};
        for(int a=0;a<2;a++){
            int k=(j+a)%2;
            double start=now();
            for(int it=0;it<reps;it++)adds<W>(k?packed:old,k?paired:orig,acc[k][0],acc[k][1]);
            samples[k].push_back((now()-start)*1e9/(reps*orig.size()));
        }
        assert(!memcmp(acc[0],acc[1],sizeof(acc[0])));
    }
    printf("add %-6s ID%d W%d dual %zu (old/orbit ns):",name.c_str(),M,W,orig.size());
    for(auto&v:samples){sort(v.begin(),v.end());printf(" %.2f[%.2f..%.2f]",v[3],v[1],v[5]);}puts("");fflush(stdout);
}
int main(int argc,char**argv){
    init();Layout l;
    auto trace=readv<Edge>("trace.bin");
    auto stress=readv<Edge>("witness.bin");
    mt19937 rng(127);
    for(auto& e:stress){e.h0=rng()&1;e.h1=rng()&1;}
    shuffle(stress.begin(),stress.end(),rng);
    if(argc>1&&string(argv[1])=="wide"){
        for(auto es:{&trace,&stress}){
            string name=es==&trace?"PSV":"stress";
            wtbench<0,1024>(l,*es,name);wtbench<0,1536>(l,*es,name);
        }
        return 0;
    }
    for(auto es:{&trace,&stress}){
        string name=es==&trace?"PSV":"stress";
        indexbench<0>(l,*es,name);indexbench<6>(l,*es,name);indexbench<7>(l,*es,name);
    }
    if(argc==1||string(argv[1])!="add")return 0;
    for(auto es:{&trace,&stress}){
        string name=es==&trace?"PSV":"stress";
        wtbench<0,512>(l,*es,name);wtbench<6,512>(l,*es,name);wtbench<7,512>(l,*es,name);
    }
}

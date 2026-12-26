"""Numerical checks of tied Threat gradients at the perspective and feature levels.
Unit-scale, non-quantized floating point with clipping. No surrogate derivative for QAT."""
import numpy as np

def selections(mode,G,H):
    for g in range(G):
        for half in (0,1):
            if mode=='partial' and g: continue
            opposite=mode in ('cross','crossrot') and (g==1 if half==0 else g!=0)
            sign=-1 if mode=='signrot' and g==half+1 else 1
            shift=64*g%H if mode.endswith('rot') and half else 0
            yield g,half,int(opposite),sign,shift

def forward(P,T,mode):
    G,H=P.shape[-2:]
    Z=P.copy()
    # P and Z [position,perspective,half,bank,column], T [position,perspective,half,column]
    for g,h,opp,sign,shift in selections(mode,G,H):
        Z[:,:,h,g]+=sign*np.roll(T[:,np.array([0,1])^opp,h],-shift,axis=-1)
    return Z

def backward(dZ,mode):
    G,H=dZ.shape[-2:]
    dT=np.zeros((*dZ.shape[:-2],H))
    for g,h,opp,sign,shift in selections(mode,G,H):
        dT[:,:,h]+=sign*np.roll(dZ[:,np.array([0,1])^opp,h,g],shift,axis=-1)
    return dT

def norms(U,V,mode):
    G,H=U.shape[-2:]
    n=(U**2).sum(axis=0)
    vn=(V**2).sum(axis=0)
    for g,h,opp,sign,shift in selections(mode,G,H):
        n[h,g]+=np.roll(vn[h],-shift)
    n=np.sqrt(n)
    k=2*(1-1/n)
    f=np.zeros_like(vn)
    for g,h,opp,sign,shift in selections(mode,G,H):
        f[h]+=np.roll(k[h,g],shift)
    return ((n-1)**2).sum(),k*U,f*V

def run(G,H,mode):
    rng=np.random.default_rng(1033)
    batch,base,threat=5,13,19
    x=rng.integers(2,size=(batch,2,base))
    y=rng.integers(2,size=(batch,2,threat))
    U=rng.normal(.064,.050,(base,2,G,H))
    V=rng.normal(0,.050,(threat,2,H))
    P=np.einsum('bsf,fhgi->bshgi',x,U)
    T=np.einsum('bsf,fhi->bshi',y,V)
    Z=forward(P,T,mode)
    # Probe M^T M on both perspectives and all channels.
    count=1 if mode=='partial' else G
    mtm=backward(Z-P,mode)
    assert np.max(abs(mtm-count*T))<2e-15
    weights=rng.normal(size=(batch,2,G,H))
    def objective(Z):
        return np.sum(weights*np.prod(np.clip(Z,0,1),axis=2))
    dZ=weights[:,:,None]*np.clip(Z[:,:,::-1],0,1)*(Z>0)*(Z<1)
    dT=backward(dZ,mode)
    dU=np.einsum('bsf,bshgi->fhgi',x,dZ)
    dV=np.einsum('bsf,bshi->fhi',y,dT)
    _,nU,nV=norms(U,V,mode)
    e1,e2=[],[]
    for _ in range(6):
        du=rng.normal(size=U.shape)
        dv=rng.normal(size=V.shape)
        dz=forward(np.einsum('bsf,fhgi->bshgi',x,du),np.einsum('bsf,fhi->bshi',y,dv),mode)
        gap=np.minimum(abs(Z),abs(1-Z))
        dt=min(1.e-6,.4*np.min(gap/(1+abs(dz))))
        f=(objective(Z+dt*dz)-objective(Z-dt*dz))/(2*dt)
        a=(du*dU).sum()+(dv*dV).sum()
        e1.append(abs(f-a)/max(1,abs(f),abs(a)))
        dt=1.e-6
        n=(norms(U+dt*du,V+dt*dv,mode)[0]-norms(U-dt*du,V-dt*dv,mode)[0])/(2*dt)
        a=(du*nU).sum()+(dv*nV).sum()
        e2.append(abs(n-a)/max(1,abs(n),abs(a)))
    print(2*G*H,2*H,mode,'%.2e'%max(e1),'%.2e'%max(e2),sep=',')
    assert max(e1+e2)<1e-6
print('FT,T,mode,max_gradient_error,max_norm_error')
for G,H in [(2,256),(3,256),(2,384)]:
    for m in 'partial repeat selfrot cross crossrot signrot'.split():run(G,H,m)

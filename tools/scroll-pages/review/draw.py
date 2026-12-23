#!/usr/bin/env python3
"""Third review: draws pages. draw.py OUT FIRST LAST [KIND ...]. SIZE=WxH fixes the region.
Format: header line, hover boxes, sticky section heads (y,h), page, bars picture."""
import sys, random, os
from PIL import Image, ImageDraw, ImageFont, ImageFilter
import numpy as np
F='/usr/share/fonts/'
FAM=[('truetype/liberation/LiberationSans-Regular.ttf','truetype/liberation/LiberationSans-Bold.ttf'),
 ('truetype/dejavu/DejaVuSans.ttf','truetype/dejavu/DejaVuSans-Bold.ttf'),
 ('opentype/inter/Inter-Regular.otf','opentype/inter/Inter-SemiBold.otf'),
 ('opentype/inter/InterDisplay-Regular.otf','opentype/inter/InterDisplay-Bold.otf'),
 ('truetype/freefont/FreeSans.ttf','truetype/freefont/FreeSansBold.ttf'),
 ('truetype/crosextra/Carlito-Regular.ttf','truetype/crosextra/Carlito-Bold.ttf')]
SERIF=[('truetype/liberation/LiberationSerif-Regular.ttf','truetype/liberation/LiberationSerif-Bold.ttf'),('truetype/crosextra/Caladea-Regular.ttf','truetype/crosextra/Caladea-Bold.ttf'),('truetype/dejavu/DejaVuSerif.ttf','truetype/dejavu/DejaVuSerif-Bold.ttf')]
MONO=['truetype/liberation/LiberationMono-Regular.ttf','truetype/dejavu/DejaVuSansMono.ttf','truetype/freefont/FreeMono.ttf']
W="""apple river stone window garden market silver forest bridge candle mirror planet rocket bottle camera pencil ticket wallet basket hammer
orange purple yellow winter summer spring autumn monday friday kitchen bedroom library station airport harbour village castle museum theatre
engine battery charger monitor keyboard printer scanner speaker headset adapter router server client socket thread memory buffer parser lexer
about after again along always another because before below between both could during either enough every first found great house just large later
learn little might never often other place point right small sound still study their there these thing think three under until water where which while world would write""".split()
KINDS=['explorer','counting','thumbs','webtable','servers','settings','chat','code','diff','article','terminal','mail','feed','json','lessons','comments','todo','japanese','products','faq']
def page(kind,seed):
    r=random.Random(f'r3-{kind}-{seed}')
    w=r.choice([400,480,566,720,854,1024,1280,1366,1600,1920,2560,3440]) if r.random()<.5 else r.randint(400,2200)
    h=r.choice([320,400,540,680,768,864,1000,1200,1440]) if r.random()<.5 else r.randint(300,1300)
    if 'SIZE' in os.environ: w,h=map(int,os.environ['SIZE'].split('x'))
    head=r.choice([0,0,24,32,56,72,110]); foot=r.choice([0,0,0,24,48]); side=r.choice([160,200,280]) if w>=850 and r.random()<.35 else 0
    if head>h*.3: head=0
    if head+foot>h*.4: foot=0
    dark=r.random()<.45; fam=r.choice(FAM); z=r.choice([12,13,14,15,16,17,20]); sc=z/14
    ft=lambda p,s:ImageFont.truetype(F+p,max(8,int(s)))
    f,b,s,big=ft(fam[0],z),ft(fam[1],z),ft(fam[0],z*.86),ft(fam[1],z*1.6)
    m=ft(r.choice(MONO),z*.95); sr=r.choice(SERIF); se,sb=ft(sr[0],z*1.15),ft(sr[1],z*1.8)
    if dark: P,I,D,L,N=r.choice([12,25,30,43]),r.choice([205,225,245]),r.choice([130,150,170]),r.choice([42,55,70]),r.choice([38,50,58])
    else: P,I,D,L,N=r.choice([255,255,252,243]),r.choice([0,25,50]),r.choice([95,110,130]),r.choice([205,222,236]),r.choice([232,240,247])
    if abs(N-P)<4: N+=8 if dark else -8
    body=h-head-foot; R=min(31000,int(body*r.uniform(3.2,5.5)))+150
    im=Image.new('L',(w,R),P); d=ImageDraw.Draw(im); B=[]; S=[]; PH=[]
    x0=side+r.choice([0,6,12,20,32]); x1=w-r.choice([16,20,36]); X=x1-x0
    T=lambda x,y,t,ff=f,c=I:d.text((x,y),str(t),font=ff,fill=c)
    TR=lambda x,y,t,ff=f,c=I:d.text((x-d.textlength(str(t),ff),y),str(t),font=ff,fill=c)
    wd=lambda n=1:' '.join(r.choice(W) for _ in range(n))
    def fitw(t,n,ff=f):
        if d.textlength(t,ff)<=n: return t
        while t and d.textlength(t+'...',ff)>n: t=t[:-1]
        return t+'...'
    def photo(x,y,pw,ph):
        PH.append((x,y,pw,ph))
        a=np.array([[r.randint(20,235) for _ in range(6)] for _ in range(5)],dtype=np.uint8)
        im.paste(Image.fromarray(a).resize((pw,ph),Image.BICUBIC),(x,y))
        for _ in range(r.randint(1,5)):
            cx,cy=x+r.randint(0,pw),y+r.randint(0,ph); q=r.randint(6,max(7,min(pw,ph)//3)); d.ellipse((max(x,cx-q),max(y,cy-q),min(x+pw-1,max(x,cx+q)),min(y+ph-1,max(y,cy+q))),fill=r.randint(20,235)) if min(x+pw-1,max(x,cx+q))>max(x,cx-q) and min(y+ph-1,max(y,cy+q))>max(y,cy-q) else None
    def folder(x,y,q): d.rectangle((x,y+q//5,x+q,y+q),fill=190); d.rectangle((x,y+q//10,x+q//2,y+q//4),fill=170)
    def doc(x,y,q): d.rectangle((x+q//6,y,x+q-q//6,y+q),fill=250 if not dark else 225,outline=140); d.rectangle((x+q//4,y+q//2,x+q-q//4,y+q//2+max(1,q//8)),fill=100)
    y=0; hw=0
    if kind in('explorer','counting'):
        rh=int(r.choice([20,22,24,30,36])*sc); q=min(rh-4,16); i=r.choice([1,8,98,995,r.randint(1,4000)]); style=r.randint(0,6); eq=r.random()<.6; names=sorted(wd(r.randint(1,3)).title() for _ in range(R//rh+2)); nf=r.randint(3,20); k=0; stem=wd().title()
        while y<R:
            fo=kind=='explorer' and k<nf
            (folder if fo else doc)(x0+6,y+(rh-q)//2,q)
            style=0 if style==2 and X<900 and False else style; n=names[k] if kind=='explorer' else [f'{stem} {i:02}.mp3',f'DSC_{i:04}.NEF',f'Shot {110000+i*7}.png',f'invoice-2026-{i:03}.pdf',f'frame_{i:06}.png',f'{i}.txt',f'Chapter {i}'][style]
            if kind=='explorer' and not fo: n+=r.choice(['.pdf','.docx','.txt','.jpg','.zip'])
            t=y+(rh-z)//2-2; c1,c2,c3=x0+int(X*.42),x0+int(X*.64),x0+int(X*.82)
            T(x0+14+q,t,fitw(n,X*.4-24-q))
            if X>330: T(c1,t,'23.12.2026 11:%02d'%(4 if eq else r.randint(0,59)),f,D)
            if X>560: T(c2,t,'File folder' if fo else r.choice(['PDF File','Text Document']) if not eq else 'File',f,D)
            if X>680 and not fo: TR(min(x1-10,c3+int(90*sc)),t,f'{r.randint(1,99999):,} KB' if not eq else '1,024 KB',f,D)
            B.append((x0,y,X,rh)); y+=rh; i+=1; k+=1
    elif kind=='thumbs':
        q=r.choice([64,96,128,160]); cw=q+r.choice([16,24,40]); ch=q+int(z*r.choice([2,3])); n=max(1,X//cw); i=r.randint(1,900); nm=r.random()<.5
        while y<R:
            for c in range(n):
                x=x0+c*cw; v=r.random()
                if v<.8: ph=r.choice([q,q*3//4]); photo(x+(cw-q)//2,y+4+q-ph,q,ph)
                else: folder(x+(cw-q)//2,y+4,q)
                t=fitw(wd(2).title() if nm else f'P{1000000+i}.JPG',cw-6,s); T(x+(cw-d.textlength(t,s))/2,y+q+7,t,s); i+=1; B.append((x,y,cw,ch))
            y+=ch
    elif kind=='webtable':
        rh=int(r.choice([33,41,49,57])*sc); i=r.randint(1,4000); zb=r.random()<.4; n=max(2,min(9,X//int(140*sc))); cw=X//n; ty=[r.randint(0,6) for _ in range(n)]; ty[0]=6
        while y<R:
            if zb and i%2: d.rectangle((x0,y,x1,y+rh-1),fill=N)
            d.line((x0,y,x1,y),fill=L); t=y+(rh-z)//2-2
            for c in range(n):
                x=x0+c*cw+8; k=ty[c]
                if k==0: T(x,t,fitw(wd(2).title(),cw-12))
                elif k==1: d.rounded_rectangle((x,t-2,x+60*sc,t+z+5),8,fill=(o:=r.choice([90,120,160]))); T(x+8,t,r.choice(['Paid','Open','Late']),s,255 if o<130 else 0)
                elif k==2: TR(x+cw-24,t,f'${r.randint(1,9999)}.{r.randint(0,99):02}')
                elif k==3: d.rounded_rectangle((x,t-3,x+50*sc,t+z+6),4,outline=D); T(x+8,t,'Edit',s,D)
                elif k==4: T(x,t,f'2026-12-{r.randint(1,28):02}',f,D)
                elif k==5: T(x,t,fitw(wd()+'@mail.com',cw-12),f,D)
                else: T(x,t,f'#{i}')
            B.append((x0,y,X,rh)); y+=rh; i+=1
    elif kind=='servers':
        rh=int(r.choice([26,32,40])*sc); i=r.choice([1,90,r.randint(1,700)])
        while y<R:
            d.ellipse((x0+8,y+rh//2-5,x0+18,y+rh//2+5),fill=140); t=y+(rh-z)//2-2; T(x0+28,t,f'server-{i:02}'); 
            if X>300: T(x0+X*3//10,t,f'10.0.{i//250}.{i%250}',f,D)
            if X>450: T(x0+X*55//100,t,r.choice(['Online','Online','Online','Offline']),f,D)
            if X>600: TR(x1-20,t,f'{r.randint(0,99)} %')
            if r.random()<2: d.line((x0,y+rh-1,x1,y+rh-1),fill=L)
            B.append((x0,y,X,rh)); y+=rh; i+=1
    elif kind=='settings':
        rh=int(r.choice([50,60,68,76])*sc); g=r.choice([0,3,8])
        while y<R:
            if r.random()<.15: S.append((y,int(38*sc))); T(x0+4,y+10,wd(2).title(),b); y+=int(38*sc); continue
            d.rounded_rectangle((x0,y,x1,y+rh-1),5,fill=N,outline=L); q=20; cx,cy=x0+18,y+rh//2-10; k=r.randint(0,3)
            [lambda:d.ellipse((cx,cy,cx+q,cy+q),outline=I,width=2),lambda:d.rectangle((cx,cy,cx+q,cy+q),outline=I,width=2),lambda:d.polygon((cx,cy+q,cx+q//2,cy,cx+q,cy+q),outline=I),lambda:d.line((cx,cy,cx+q,cy+q),fill=I,width=3)][k]()
            T(x0+54,y+rh//2-z-3,wd(r.randint(1,3)).capitalize()); T(x0+54,y+rh//2+3,fitw(wd(r.randint(3,9)).capitalize(),X-170),s,D)
            if r.random()<.6:
                on=r.random()<.6; tx=x1-60; d.rounded_rectangle((tx,cy,tx+40,cy+20),10,fill=110 if on else P,outline=D); d.ellipse((tx+(24 if on else 4),cy+4,tx+(36 if on else 16),cy+16),fill=P if on else D); TR(tx-10,cy+1,'On' if on else 'Off')
            else: d.line((x1-34,cy+4,x1-28,cy+10,x1-34,cy+16),fill=I,width=2)
            B.append((x0,y,X,rh)); y+=rh+g
    elif kind=='chat':
        mi=0
        while y<R:
            if r.random()<.06: t='Yesterday'; T(x0+X//2-30,y+6,t,s,D); y+=z+16
            n=r.randint(1,4); photo(x0+8,y+6,34,34); T(x0+54,y+4,r.choice(['Mia','Noah','Ada Lin','Oskar','you']),b); mi+=r.randint(0,9); T(x0+54+int(95*sc),y+5,'%02d:%02d'%(8+mi//60%16,mi%60),s,D); y0=y; y+=z+10
            for _ in range(n):
                q=r.random()
                if q<.1: ph=r.randint(80,220); photo(x0+54,y,min(X-70,r.randint(120,320)),ph); y+=ph+6
                elif q<.3: T(x0+54,y,r.choice(['ok','yes','+1','thanks','hm'])); y+=z+7
                else: T(x0+54,y,fitw(wd(r.randint(3,18)),X-70)); y+=z+7
            y+=8; B.append((x0,y0,X,y-y0))
    elif kind in('code','json','diff'):
        lh=int(z*r.choice([1.3,1.45,1.6])); i=r.randint(1,900); ind=0; k=0
        while y<R:
            q=r.random(); g=x0+int(54*sc)
            if kind=='json':
                t=['{','  "id": %d,'%(1000+i),'  "name": "%s",'%wd(),'  "active": %s,'%r.choice(['true','false']),'  "tags": [],','},'][k%6]; ind=1
            else:
                t='' if q<.14 else '}' if q<.25 and ind else f'fn {wd()}_{wd()}(&self) '+'{' if q<.33 else f'if {wd()}.{wd()}() '+'{' if q<.4 else '// '+wd(r.randint(2,9)) if q<.5 else 'return;' if q<.55 else f'{wd()}.{wd()}({wd()}, {r.randint(0,99)});'
                if t=='}': ind-=1
            if kind=='diff' and r.random()<.3: d.rectangle((g-4,y,x1,y+lh-1),fill=(P*4+(90 if r.random()<.5 else 160))//5)
            TR(g-14,y+1,i,m,D)
            for u in range(ind): d.line((g+u*int(28*sc),y,g+u*int(28*sc),y+lh),fill=L)
            T(g+ind*int(28*sc),y+1,t,m)
            if t.endswith('{') and kind!='json' and ind<6: ind+=1
            B.append((x0,y,X,lh)); y+=lh; i+=1; k+=1
    elif kind=='terminal':
        lh=int(z*1.25)+r.randint(0,3); T0=0.
        st=r.randint(0,2)
        while y<R:
            T0+=r.random()*.4
            t=[f'   Compiling {wd()}-{wd()} v{r.randint(0,4)}.{r.randint(0,30)}.{r.randint(0,9)}',f'[{T0:12.6f}] {wd()}: {wd(r.randint(2,7))} 0x{r.randint(0,65535):04x}',f'-rw-r--r-- 1 user user {r.randint(1,999999):7} Dec 23 11:{r.randint(0,59):02} {wd()}.{r.choice(["rs","txt","log"])}'][st]
            T(x0,y,t,m); B.append((x0,y,X,lh)); y+=lh
    elif kind=='article':
        lh=int(z*1.15*1.55); mw=min(X,r.choice([640,720,900,9999])); y=10; bx=mw<X-300
        if bx: photo(x0+mw+40,20,220,260)
        while y<R:
            q=r.random()
            if q<.13: T(x0,y+14,wd(r.randint(2,4)).capitalize(),sb); y+=int(z*3.4)
            elif q<.22: ph=r.randint(140,420); photo(x0,y,min(mw,r.randint(260,800)),ph); T(x0,y+ph+4,wd(5),s,D); y+=ph+z+22
            elif q<.34:
                for _ in range(r.randint(3,8)): d.ellipse((x0+10,y+lh//2-4,x0+15,y+lh//2+1),fill=I); T(x0+26,y,wd(r.randint(1,7)),se); y+=lh
                y+=12
            else:
                for _ in range(r.randint(2,7)):
                    t=wd()
                    while True:
                        n=t+' '+wd()
                        if d.textlength(n,se)>mw: break
                        t=n
                    T(x0,y,t,se); y+=lh
                y+=lh//2+4
    elif kind=='mail':
        rh=int(r.choice([40,44,72,86])*sc); one=rh<60
        while y<R:
            un=r.random()<.3; fo=b if un else f; d.line((x0,y+rh-1,x1,y+rh-1),fill=L); a=r.choice(['LinkedIn','Amazon','Mum','GitHub','Dana Reyes','Bank','Tom','Newsletter']); d.rectangle((x0+10,y+rh//2-7,x0+24,y+rh//2+7),outline=D)
            if one: T(x0+36,y+(rh-z)//2-1,a,fo); T(x0+36+int(130*sc),y+(rh-z)//2-1,fitw(wd(r.randint(3,20)),X-240*sc),fo)
            else: T(x0+36,y+6,a,fo); T(x0+36,y+8+z,fitw(wd(r.randint(2,9)).capitalize(),X-60),fo); T(x0+36,y+12+2*z,fitw(wd(18),X-60),s,D)
            TR(x1-8,y+8,'%d Dec'%(23-y*20//R),s,D); B.append((x0,y,X,rh)); y+=rh
    elif kind=='feed':
        mw=min(X,600); xx=x0+(X-mw)//2
        while y<R:
            y0=y; photo(xx+10,y+10,40,40); T(xx+60,y+10,wd(2).title(),b); T(xx+60,y+14+z,f'{r.randint(1,23)} h',s,D); y+=62
            for _ in range(r.randint(0,4)): T(xx+10,y,fitw(wd(16),mw-20)); y+=z+7
            if r.random()<.7: ph=r.randint(200,520); photo(xx,y+4,mw,ph); y+=ph+8
            T(xx+20,y+8,'Like',b,D); T(xx+mw//3,y+8,'Comment',b,D); T(xx+2*mw//3,y+8,'Share',b,D); y+=z+24; d.rectangle((xx,y0,xx+mw,y),outline=L); y+=12
    elif kind=='lessons':
        rh=int(r.choice([36,44,56])*sc); i=1
        while y<R:
            if i%9==0: S.append((y,rh)); d.rectangle((x0,y,x1,y+rh-1),fill=N); T(x0+10,y+rh//2-z//2-2,f'Section {i//9+1}: '+wd(2).title(),b); y+=rh
            d.ellipse((x0+12,y+rh//2-8,x0+28,y+rh//2+8),outline=D,width=2); T(x0+40,y+rh//2-z//2-2,f'{i}. '+r.choice(['Introduction','Exercise','Quiz','Summary',wd(3).capitalize()])); TR(x1-10,y+rh//2-z//2-2,f'{r.randint(1,20)}:{r.randint(0,59):02}',s,D); B.append((x0,y,X,rh)); y+=rh; i+=1
    elif kind=='comments':
        while y<R:
            de=r.randint(0,4); x=x0+10+de*18; y0=y
            for u in range(de): d.line((x0+14+u*18,y,x0+14+u*18,y+400),fill=L)
            T(x+8,y+4,f'{wd()}_{r.randint(1,99)}  {r.randint(1,400)} points  {r.randint(1,23)} hours ago',s,D); y+=z+8
            for _ in range(r.randint(1,6)): T(x+8,y,fitw(wd(22),x1-x-20)); y+=z+6
            T(x+8,y+2,'Reply   Share   Report',s,D); y+=z+14; d.rectangle((x0,y,x1,y+440),fill=P)
    elif kind=='todo':
        rh=int(r.choice([30,38,46])*sc)
        while y<R:
            dn=r.random()<.3; d.rounded_rectangle((x0+10,y+rh//2-8,x0+26,y+rh//2+8),3,outline=D,fill=110 if dn else P); t=wd(r.randint(1,5)).capitalize(); T(x0+38,y+rh//2-z//2-2,t,f,D if dn else I); B.append((x0,y,X,rh)); y+=rh
    elif kind=='japanese':
        jf=ft('opentype/ipafont-gothic/ipag.ttf',z*1.1); lh=int(z*1.8); C=[chr(c) for c in list(range(0x3042,0x3093))+list(range(0x4e00,0x4f80))+[0x3001,0x3002]]; mw=min(X,900); n=int(mw/(z*1.1))-1; y=6
        while y<R:
            for _ in range(r.randint(2,7)): T(x0,y,''.join(r.choice(C) for _ in range(n)),jf); y+=lh
            T(x0,y,''.join(r.choice(C) for _ in range(r.randint(2,n))),jf); y+=int(lh*1.6)
    elif kind=='products':
        cw=r.choice([190,240,290]); n=max(1,X//cw); cw=X//n; q=cw-r.choice([20,30]); ch=q+int(110*sc)
        while y<R:
            for c in range(n):
                x=x0+c*cw; pq=r.choice([q,q*4//5]); photo(x+8+(q-pq)//2,y+8,pq,q-4); T(x+8,y+q+10,fitw(wd(4).title(),q)); T(x+8,y+q+14+z,'*****  (%d)'%r.randint(1,999),s,D); T(x+8,y+q+22+2*z,f'{r.randint(2,900)},99',b); B.append((x,y,cw,ch))
            y+=ch
    elif kind=='faq':
        rh=int(r.choice([48,60])*sc)
        while y<R: d.rounded_rectangle((x0,y+3,x1,y+rh-4),6,outline=L); T(x0+16,y+rh//2-z//2-2,fitw(wd(r.randint(3,9)).capitalize()+'?',X-60)); d.line((x1-30,y+rh//2,x1-18,y+rh//2),fill=I,width=2); d.line((x1-24,y+rh//2-6,x1-24,y+rh//2+6),fill=I,width=2); B.append((x0,y,X,rh)); y+=rh
    o=Image.new('L',(w,h),P); im2=im; d=ImageDraw.Draw(o)
    if head:
        c=r.choice([N,60,P]); d.rectangle((0,0,w,head-1),fill=c); d.line((0,head-1,w,head-1),fill=L); tc=235 if c<128 else 20; ff=b if head<50 else big
        for k in range(1+max(0,(w-40)//170)):
            if k==0 or r.random()<.6: d.text((14+k*170,(head-ff.size)//2-1),r.choice(['Name','Type','Home','Size','Docs','Help']) ,font=ff if k==0 else f,fill=tc)
    if foot: d.rectangle((0,h-foot,w,h-1),fill=N); d.text((12,h-foot+(foot-z)//2-1),f'{r.randint(20,900)} items',font=s,fill=I)
    if side:
        d.rectangle((0,head,side-1,h-foot-1),fill=N); y=head+10
        while y+z+8<h-foot: d.rectangle((12,y,24,y+12),fill=D); d.text((34,y),wd(1).title(),font=f,fill=I); y+=int(z*2.1)
    return [w,h,R,head,side,foot,int(dark),P,len(B),len(S),len(PH)],B,S+PH,im2,o
if __name__=='__main__':
    out,a,zz=sys.argv[1],int(sys.argv[2]),int(sys.argv[3]); os.makedirs(out,exist_ok=True)
    for kind in sys.argv[4:] or KINDS:
        for seed in range(a,zz):
            g,B,S,im,o=page(kind,seed)
            with open(f'{out}/{kind}-{seed}.pg','wb') as t:
                t.write((' '.join(map(str,g))+'\n').encode())
                for x in B+S: t.write((' '.join(map(str,x))+'\n').encode())
                t.write(im.tobytes()); t.write(o.tobytes())

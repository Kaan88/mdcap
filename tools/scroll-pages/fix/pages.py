#!/usr/bin/env python3
"""Draws pages with real fonts: pages.py OUT FIRST LAST [KIND ...]. One .pg file each.
A .pg is a text header, the boxes that shade under the pointer, then two grey pictures:
the page, and the region with its bars and an empty middle. SIZE=3440x1440 fixes the region.
Development seeds: 0-12, 100-124, 1000-1022, 2000-2020. Held back, run once: 3000-3018 (pages up to 6 MB)."""
import sys, random, os
from PIL import Image, ImageDraw, ImageFont
F='/usr/share/fonts/'
SANS=[F+'truetype/crosextra/Carlito-Regular.ttf',F+'truetype/liberation/LiberationSans-Regular.ttf',
 F+'truetype/dejavu/DejaVuSans.ttf',F+'opentype/inter/Inter-Regular.otf']
BOLD=[F+'truetype/crosextra/Carlito-Bold.ttf',F+'truetype/liberation/LiberationSans-Bold.ttf',
 F+'truetype/dejavu/DejaVuSans-Bold.ttf',F+'opentype/inter/Inter-Bold.otf']
MONO=[F+'truetype/liberation/LiberationMono-Regular.ttf',F+'truetype/dejavu/DejaVuSansMono.ttf']
WORDS="""the of and to in is was for on that by with as at from this are be or an it not have which has but were
one all also been two first new more other time after when some only them over most years many state year such then up
people into can between later made while where there may use system general under part during number local group each set
region small light water house long great city public early member order company service power line school road game water
report order invoice budget meeting notes design review release update summary contract travel project account customer""".split()
KINDS=['table','files','settings','chat','code','log','article','mail','cards','icons','alike','sheet']
def page(kind,seed):
    r=random.Random(f'{kind}-{seed}')
    w=r.choice([400,526,597,640,800,960,1200,1440,1920,2560,3440]) if r.random()<.6 else r.randint(400,2000)
    h=r.choice([300,360,420,473,600,720,900,1080,1300,1440]) if r.random()<.6 else r.randint(300,1200)
    if 'SIZE' in os.environ: w,h=map(int,os.environ['SIZE'].split('x'))
    head=r.choice([0,0,48,60,64,96,128]); foot=r.choice([0,0,0,40,56])
    side=r.choice([180,220,260]) if w>=800 and r.random()<.35 else 0
    if head+foot>h*0.45: foot=0
    if head>h*0.35: head=0
    dark=r.random()<.4
    fi=r.randrange(4); size=r.choice([13,14,15,16,18]); 
    f=ImageFont.truetype(SANS[fi],size); b=ImageFont.truetype(BOLD[fi],size); s=ImageFont.truetype(SANS[fi],size-2)
    m=ImageFont.truetype(MONO[r.randrange(2)],size-1)
    big=ImageFont.truetype(BOLD[fi],size+8)
    if dark: paper,ink,dim,line,panel,accent=r.choice([18,24,32,40]),r.choice([215,230,240]),r.choice([140,160]),r.choice([48,60]),r.choice([44,52]),130
    else: paper,ink,dim,line,panel,accent=r.choice([255,255,250,246]),r.choice([20,33,40]),r.choice([90,105,120]),r.choice([215,225,235]),r.choice([238,244]),105
    body=h-head-foot; rows=min(32000,int(body*r.uniform(3.5,5.5)))+200
    im=Image.new('L',(w,rows),paper); d=ImageDraw.Draw(im); boxes=[]
    x0=side+r.choice([8,16,24]); x1=w-r.choice([18,24,40]); W=x1-x0
    T=lambda x,y,t,font=f,c=ink:d.text((x,y),t,font=font,fill=c)
    word=lambda n=1:' '.join(r.choice(WORDS) for _ in range(n))
    def picture(x,y,pw,ph,plain):
        if plain: d.rectangle((x,y,x+pw-1,y+ph-1),fill=(paper*3+128)//4 if plain==1 else r.randint(60,200)); return
        base=r.randint(50,200); q=r.randint(5,14)
        for yy in range(y,y+ph,q):
            for xx in range(x,x+pw,q): d.rectangle((xx,yy,min(xx+q,x+pw)-1,min(yy+q,y+ph)-1),fill=max(0,min(255,base+r.randint(-60,60))))
    if kind=='table':
        rh=r.choice([size+10,32,36,40,48]); y=0; i=r.choice([1,r.randint(1,900),r.randint(1000,9000)]); zebra=r.random()<.4; n=max(2,min(8,W//150)); cw=W//n
        day=r.randint(1,28)
        while y<rows:
            if zebra and i%2: d.rectangle((x0,y,x1,y+rh-1),fill=panel)
            else: d.line((x0,y,x1,y),fill=line)
            t=y+(rh-size)//2-2; T(x0+8,t,str(i))
            for c in range(1,n):
                k=c%4
                if k==1: T(x0+c*cw,t,r.choice(['Anna','Ben','Clara','David','Emma','Frank','Grace','Henry'])+' '+r.choice(['Adams','Baker','Clark','Davis','Evans','Moore'])) 
                elif k==2: T(x0+c*cw,t,r.choice(['Active','Pending','Closed']),c=dim)
                elif k==3: T(x0+c*cw,t,f'2026-{r.randint(10,12)}-{(day+i)%28+1:02}')
                else: T(x0+c*cw,t,f'{r.randint(1,999)}.{r.randint(0,99):02}')
            boxes.append((x0,y,W,rh)); y+=rh; i+=1
    elif kind=='files':
        rh=r.choice([22,24,28,32,40]); y=0; i=r.choice([1,997,1002,r.randint(1,9000)]); st=r.choice(['IMG_%04d','DSC%05d','Scan %d','report-%03d','IMG_%04d']); ext=r.choice(['.jpg','.png','.pdf','']); same=r.random()<.6
        while y<rows:
            d.rectangle((x0+4,y+rh//2-8,x0+18,y+rh//2+7),fill=accent); d.rectangle((x0+7,y+rh//2-4,x0+15,y+rh//2+3),fill=panel)
            t=y+(rh-size)//2-2; T(x0+28,t,st%i+ext)
            if W>330: T(x0+W*45//100,t,'23.12.2026 14:%02d'%(10 if same else i%60),c=dim)
            if W>480: T(x0+W*68//100,t,'JPG File',c=dim)
            if W>560: T(x0+W*85//100,t,'2,4 MB' if same else f'{r.randint(1,9)},{r.randint(0,9)} MB',c=dim)
            boxes.append((x0,y,W,rh)); y+=rh; i+=1
    elif kind=='settings':
        rh=r.choice([48,56,64,72]); y=0; gap=r.choice([0,0,4]); card=r.random()<.5
        while y<rows:
            if r.random()<.12: T(x0+4,y+14,word(2).title(),b); y+=44; continue
            if card: d.rounded_rectangle((x0,y,x1,y+rh-2),6,fill=panel)
            else: d.line((x0,y,x1,y),fill=line)
            T(x0+14,y+8,word(r.randint(1,4)).capitalize())
            if rh>48: T(x0+14,y+10+size,word(r.randint(3,7))[:max(8,W//10)],s,dim)
            on=r.random()<.5; tx=x1-58; ty=y+rh//2-10
            d.rounded_rectangle((tx,ty,tx+40,ty+20),10,fill=accent if on else dim); d.ellipse((tx+(22 if on else 3),ty+3,tx+(36 if on else 17),ty+17),fill=255 if not dark else 20)
            boxes.append((x0,y,W,rh)); y+=rh+gap
    elif kind=='chat':
        y=8; mi=r.randint(0,600)
        while y<rows:
            me=r.random()<.4; mi+=r.choice([0,0,1,3]); n=r.randint(1,3); mw=min(W-60,r.randint(140,460)); short=r.random()<.25
            ls=[r.choice(['ok','yes','Thanks!','sure','on my way','lol'])] if short else [word(max(2,mw//52)) for _ in range(n)]
            bw=max(int(max(d.textlength(l,f) for l in ls))+24,60); bh=len(ls)*(size+5)+28; x=x1-bw if me else x0+44
            if not me: d.ellipse((x0+4,y+2,x0+36,y+34),fill=r.choice([90,120,150]))
            d.rounded_rectangle((x,y,x+bw,y+bh),10,fill=accent if me else panel)
            for k,l in enumerate(ls): T(x+12,y+6+k*(size+5),l,c=ink if not me else (250 if not dark else 10))
            T(x+12,y+bh-18,'%02d:%02d'%(9+mi//60,mi%60),s,dim)
            boxes.append((x0,y-4,W,bh+8)); y+=bh+r.choice([6,12])
    elif kind=='code':
        lh=size+r.choice([4,5,7]); y=2; i=r.randint(1,400); ind=0
        while y<rows:
            T(x0,y,f'{i:4}',m,dim); i+=1; q=r.random()
            if q<.12: t=''
            elif q<.24 and ind: ind-=1; t='}'
            elif q<.4: t=f'if {r.choice(WORDS)}.{r.choice(WORDS)}() '+'{'; 
            elif q<.5: t='return None;'
            elif q<.6: t='// '+word(r.randint(3,8))
            else: t=f'let {r.choice(WORDS)} = {r.choice(WORDS)}({r.choice(WORDS)}, {r.randint(0,99)});'
            T(x0+50+ind*32,y,t,m); 
            if t.endswith('{') and ind<5: ind+=1
            boxes.append((x0,y,W,lh)); y+=lh
    elif kind=='log':
        lh=size+r.choice([3,5,8]); y=3; t=r.randint(30000,60000); ms=[word(r.randint(4,8)) for _ in range(r.randint(4,9))]
        while y<rows:
            t+=r.choice([0,0,1,1,2,7]); a=r.choice(ms)
            T(x0,y,f'{t//3600:02}:{t//60%60:02}:{t%60:02}.{r.randint(0,999):03} {r.choice(["INFO ","INFO ","DEBUG","WARN "])} {a} id={r.randint(100,9999)}',m); boxes.append((x0,y,W,lh)); y+=lh
    elif kind=='article':
        y=14; mw=min(W,r.choice([680,760,10000])); lh=int(size*1.5)
        while y<rows:
            q=r.random()
            if q<.12: T(x0,y+8,word(4).capitalize(),big); y+=52
            elif q<.22: ph=r.randint(120,320); picture(x0,y,min(mw,r.randint(200,700)),ph,0); y+=ph+16
            else:
                for _ in range(r.randint(2,6)):
                    t=''; 
                    while d.textlength(t,f)<mw*(.93)-60: t+=r.choice(WORDS)+' '
                    T(x0,y,t); y+=lh
                T(x0,y,word(r.randint(1,4))+'.'); y+=lh+14
    elif kind=='mail':
        rh=r.choice([64,72,84]); y=0
        while y<rows:
            d.line((x0,y,x1,y),fill=line); d.ellipse((x0+8,y+14,x0+44,y+50),fill=r.choice([90,120,150]))
            T(x0+58,y+8,r.choice(['Anna Moore','Ben Clark','Build robot','GitHub','Newsletter','Grace Evans']),b); T(x1-70,y+8,'%02d:%02d'%(r.randint(0,23),r.randint(0,59)),s,dim)
            T(x0+58,y+10+size,word(r.randint(2,6)).capitalize()[:max(10,(W-150)//9)]); 
            if rh>64: T(x0+58,y+12+2*size,word(min(16,(W-120)//60)),s,dim)
            boxes.append((x0,y,W,rh)); y+=rh
    elif kind=='cards':
        cw=r.choice([220,260,300]); n=max(1,W//cw); ch=r.choice([260,300,340]); plain=r.choice([0,1,1]); y=6
        while y<rows:
            for c in range(n):
                x=x0+c*cw; d.rounded_rectangle((x,y,x+cw-14,y+ch-14),6,outline=line,fill=paper); picture(x+8,y+8,cw-30,ch-150,plain)
                T(x+10,y+ch-134,(word(1)+' '+word(1)).title(),b); T(x+10,y+ch-112,'Free delivery in 2 days',s,dim); T(x+10,y+ch-92,'%d.%02d'%(r.randint(3,900),r.choice([0,50,95,99])),b)
                d.rounded_rectangle((x+10,y+ch-60,x+110,y+ch-32),5,fill=accent); T(x+22,y+ch-56,'Add to cart',s,250 if not dark else 10); boxes.append((x,y,cw-14,ch-14))
            y+=ch
    elif kind=='icons':
        cw=r.choice([96,110,130]); n=max(1,W//cw); ch=r.choice([100,116]); i=r.randint(1,2000); y=4
        while y<rows:
            for c in range(n):
                x=x0+c*cw; d.rectangle((x+cw//2-24,y+8,x+cw//2+24,y+56),fill=accent); d.rectangle((x+cw//2-16,y+18,x+cw//2+16,y+46),fill=panel); t='IMG_%04d'%i; T(x+cw//2-d.textlength(t,s)/2,y+64,t,s); i+=1; boxes.append((x,y,cw-4,ch-4))
            y+=ch
    elif kind=='alike':
        rh=r.choice([24,30,36]); y=0; i=r.choice([1,r.randint(1,999),r.randint(1000,9000)])
        while y<rows: d.line((x0,y,x1,y),fill=line); T(x0+8,y+(rh-size)//2-2,f'Item {i}'); T(x0+130,y+(rh-size)//2-2,word_fixed(W),c=dim); boxes.append((x0,y,W,rh)); y+=rh; i+=1
    else: # sheet
        rh=r.choice([20,22,24]); y=0; i=r.randint(1,300); cw=r.choice([80,100,120])
        while y<rows:
            d.line((x0,y,x1,y),fill=line); T(x0+4,y+2,str(i),s,dim)
            for c in range(1,W//cw):
                d.line((x0+c*cw,y,x0+c*cw,y+rh),fill=line)
                if r.random()<.35: T(x0+c*cw+6,y+2,str(r.randint(1,9999)) if c%3 else word(),s)
            y+=rh; i+=1
    o=Image.new('L',(w,h),paper); q=ImageDraw.Draw(o)
    if head:
        c=r.choice([panel,40,paper]); q.rectangle((0,0,w,head-1),fill=c); q.line((0,head-1,w,head-1),fill=line)
        tc=230 if c<128 else 30; q.text((16,head//2-12),word(2).title(),font=big,fill=tc)
        for k in range(min(5,(w-260)//110)): q.text((250+k*110,head//2-8),r.choice(WORDS).title(),font=f,fill=tc)
    if foot:
        q.rectangle((0,h-foot,w,h-1),fill=panel); q.line((0,h-foot,w,h-foot),fill=line); q.text((16,h-foot+12),'%d items  -  '%r.randint(9,999)+word(2),font=s,fill=ink)
    if side:
        q.rectangle((0,head,side-1,h-foot-1),fill=panel); y=head+14
        while y+size+8<h-foot: q.text((18,y),word(r.randint(1,2)).title(),font=f,fill=ink); y+=size+16
    return dict(w=w,h=h,rows=rows,head=head,side=side,foot=foot,dark=int(dark)),boxes,im,o
def word_fixed(W): return ' '.join(WORDS[k%20] for k in range(max(2,min(30,(W-180)//60))))
def main():
    out,a,z=sys.argv[1],int(sys.argv[2]),int(sys.argv[3]); os.makedirs(out,exist_ok=True)
    for kind in sys.argv[4:] or KINDS:
        for seed in range(a,z):
            g,boxes,im,o=page(kind,seed)
            with open(f'{out}/{kind}-{seed}.pg','wb') as t:
                t.write((' '.join(str(g[k]) for k in('w','h','rows','head','side','foot','dark'))+f' {len(boxes)}\n').encode())
                for x in boxes: t.write(('%d %d %d %d\n'%x).encode())
                t.write(im.tobytes()); t.write(o.tobytes())
if __name__=='__main__': main()

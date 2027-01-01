#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <objidl.h>
#include <gdiplus.h>
#include <shellapi.h>
#include <atomic>
#include <random>
#include <string>
#include <thread>
#include <vector>
#include <cstdio>
using std::string;

const int PORT=5599;
std::atomic<int> fps{60},resIdx{0};
std::atomic<bool> vertical{true},touch{false},usb{false},quitting{false},dirty{true};
HWND win,status,cbRes,cbFps,chkV,chkT;
char ini[MAX_PATH],token[7];
const int RES[3][2]={{720,1600},{540,1200},{1080,2400}}; // Moto G20 = 720x1600
NOTIFYICONDATAA nid={};

void say(const char*s){SetWindowTextA(status,s);}
void save(const char*k,const string&v){WritePrivateProfileStringA("a",k,v.c_str(),ini);}
string load(const char*k,const char*d){char b[128];GetPrivateProfileStringA("a",k,d,b,128,ini);return b;}

bool findVirtual(char*name){
  DISPLAY_DEVICEA d={sizeof(d)};
  for(int i=0;EnumDisplayDevicesA(0,i,&d,0);i++)
    if(strstr(d.DeviceString,"Virtual Display")||strstr(d.DeviceString,"IddSample")){strcpy(name,d.DeviceName);return true;}
  return false;
}
// liga (com a resolucao escolhida) ou desconecta o monitor virtual
bool setMonitor(bool on){
  char n[32];if(!findVirtual(n))return false;
  DEVMODEA m={};m.dmSize=sizeof(m);
  bool attached=EnumDisplaySettingsA(n,ENUM_CURRENT_SETTINGS,&m)&&m.dmPelsWidth;
  if(!attached){m.dmPosition.x=GetSystemMetrics(SM_CXSCREEN);m.dmPosition.y=0;}
  int w=RES[resIdx][0],h=RES[resIdx][1];
  m.dmPelsWidth=on?(vertical?w:h):0;m.dmPelsHeight=on?(vertical?h:w):0;
  m.dmFields=DM_POSITION|DM_PELSWIDTH|DM_PELSHEIGHT;
  LONG r=ChangeDisplaySettingsExA(n,&m,0,CDS_UPDATEREGISTRY|CDS_NORESET,0);
  ChangeDisplaySettingsExA(0,0,0,0,0);
  return r==DISP_CHANGE_SUCCESSFUL;
}
RECT area(bool&virt){
  char n[32];DEVMODEA m={};m.dmSize=sizeof(m);
  virt=findVirtual(n)&&EnumDisplaySettingsA(n,ENUM_CURRENT_SETTINGS,&m)&&m.dmPelsWidth;
  if(virt){LONG x=m.dmPosition.x,y=m.dmPosition.y;return {x,y,x+(LONG)m.dmPelsWidth,y+(LONG)m.dmPelsHeight};}
  return {0,0,GetSystemMetrics(SM_CXSCREEN),GetSystemMetrics(SM_CYSCREEN)};
}
bool grab(RECT r,std::vector<char>&out){
  int w=r.right-r.left,h=r.bottom-r.top;
  HDC s=GetDC(0),m=CreateCompatibleDC(s);HBITMAP b=CreateCompatibleBitmap(s,w,h);
  HGDIOBJ old=SelectObject(m,b);
  bool ok=BitBlt(m,0,0,w,h,s,r.left,r.top,SRCCOPY|CAPTUREBLT);
  CURSORINFO c={sizeof(c)};
  if(GetCursorInfo(&c)&&c.flags==CURSOR_SHOWING){
    ICONINFO ii={};GetIconInfo(c.hCursor,&ii);
    DrawIconEx(m,c.ptScreenPos.x-r.left-ii.xHotspot,c.ptScreenPos.y-r.top-ii.yHotspot,c.hCursor,0,0,0,0,DI_NORMAL);
    DeleteObject(ii.hbmMask);DeleteObject(ii.hbmColor);
  }
  SelectObject(m,old);
  if(ok){
    static const CLSID jpg={0x557cf401,0x1a04,0x11d3,{0x9a,0x73,0,0,0xf8,0x1e,0xf3,0x2e}};
    ULONG q=85;Gdiplus::EncoderParameters p;p.Count=1;
    p.Parameter[0]={Gdiplus::EncoderQuality,1,Gdiplus::EncoderParameterValueTypeLong,&q};
    IStream*st=0;CreateStreamOnHGlobal(0,TRUE,&st);
    {Gdiplus::Bitmap bm(b,0);ok=bm.Save(st,&jpg,&p)==Gdiplus::Ok;}
    STATSTG info;st->Stat(&info,STATFLAG_NONAME);
    HGLOBAL g;GetHGlobalFromStream(st,&g);
    char*d=(char*)GlobalLock(g);out.assign(d,d+info.cbSize.LowPart);GlobalUnlock(g);st->Release();
  }
  DeleteObject(b);DeleteDC(m);ReleaseDC(0,s);return ok;
}
bool sendAll(SOCKET s,const char*p,int n){while(n>0){int k=send(s,p,n,0);if(k<=0)return false;p+=k;n-=k;}return true;}
bool readLine(SOCKET s,string&l){l.clear();char c;while(l.size()<100){if(recv(s,&c,1,0)!=1)return false;if(c=='\n')return true;l+=c;}return false;}
void inject(char type,int x,int y,RECT r){ // x,y de 0 a 10000
  int vx=GetSystemMetrics(SM_XVIRTUALSCREEN),vy=GetSystemMetrics(SM_YVIRTUALSCREEN);
  int vw=GetSystemMetrics(SM_CXVIRTUALSCREEN),vh=GetSystemMetrics(SM_CYVIRTUALSCREEN);
  int px=r.left+(r.right-r.left-1)*x/10000,py=r.top+(r.bottom-r.top-1)*y/10000;
  INPUT in={};in.type=INPUT_MOUSE;
  in.mi.dx=(px-vx)*65535LL/(vw-1);in.mi.dy=(py-vy)*65535LL/(vh-1);
  in.mi.dwFlags=MOUSEEVENTF_MOVE|MOUSEEVENTF_ABSOLUTE|MOUSEEVENTF_VIRTUALDESK;
  if(type=='D')in.mi.dwFlags|=MOUSEEVENTF_LEFTDOWN;
  if(type=='U')in.mi.dwFlags|=MOUSEEVENTF_LEFTUP;
  SendInput(1,&in,sizeof(in));
}
void session(SOCKET c,bool local){
  std::vector<char> img;string l;bool down=false;RECT r={};
  while(!quitting){
    if(usb&&!local)break; // cabo plugado: celular reconecta pelo USB
    if(dirty.exchange(false)){setMonitor(true);Sleep(500);}
    DWORD t=GetTickCount();bool virt;r=area(virt);
    say(!virt?"Sem monitor virtual: espelhando a tela principal":local?"Conectado por cabo USB":"Conectado por Wi-Fi");
    if(!grab(r,img)){Sleep(200);continue;}
    u_long n=htonl(img.size());
    if(!sendAll(c,(char*)&n,4)||!sendAll(c,img.data(),img.size()))break;
    bool ack=false;
    while(!ack&&readLine(c,l)){
      char type;int x,y;
      if(l=="A")ack=true;
      else if(touch&&sscanf(l.c_str(),"%c %d %d",&type,&x,&y)==3){inject(type,x,y,r);down=type!='U';}
    }
    if(!ack)break;
    int wait=1000/fps-(int)(GetTickCount()-t);if(wait>0)Sleep(wait);
  }
  if(down)inject('U',5000,5000,r);
  if(quitting){u_long z=0;sendAll(c,(char*)&z,4);}
}
void server(){
  SOCKET s=socket(AF_INET,SOCK_STREAM,0);
  sockaddr_in a={};a.sin_family=AF_INET;a.sin_port=htons(PORT);
  if(bind(s,(sockaddr*)&a,sizeof(a))||listen(s,2)){say("Porta 5599 ocupada");return;}
  while(!quitting){
    sockaddr_in p={};int len=sizeof(p);SOCKET c=accept(s,(sockaddr*)&p,&len);
    if(c==INVALID_SOCKET)continue;
    DWORD to=5000;setsockopt(c,SOL_SOCKET,SO_RCVTIMEO,(char*)&to,sizeof(to));
    setsockopt(c,SOL_SOCKET,SO_SNDTIMEO,(char*)&to,sizeof(to));
    BOOL nd=1;setsockopt(c,IPPROTO_TCP,TCP_NODELAY,(char*)&nd,sizeof(nd));
    string l,key=load("key","");
    if(readLine(c,l)&&(l==token||(!key.empty()&&l==key))){
      if(l==token){std::random_device rd;char h[33];for(int i=0;i<4;i++)sprintf(h+i*8,"%08x",(unsigned)rd());key=h;save("key",key);}
      string ok="OK "+key+"\n";
      if(sendAll(c,ok.data(),ok.size()))session(c,(ntohl(p.sin_addr.s_addr)>>24)==127);
      if(!quitting)say("Aguardando o celular...");
    }else{sendAll(c,"NO\n",3);Sleep(2000);}
    closesocket(c);
  }
}
void cable(){ // adb reverse: o celular acessa o PC pelo cabo
  while(!quitting){
    char cmd[]="adb -d reverse tcp:5599 tcp:5599";
    STARTUPINFOA si={sizeof(si)};PROCESS_INFORMATION pi;DWORD code=1;
    if(CreateProcessA(0,cmd,0,0,0,CREATE_NO_WINDOW,0,0,&si,&pi)){
      WaitForSingleObject(pi.hProcess,8000);GetExitCodeProcess(pi.hProcess,&code);
      CloseHandle(pi.hProcess);CloseHandle(pi.hThread);
    }
    usb=code==0;Sleep(3000);
  }
}
string localIps(){
  char h[256];gethostname(h,256);hostent*e=gethostbyname(h);string r;
  for(int i=0;e&&e->h_addr_list[i];i++)r+=string(i?"  ou  ":"")+inet_ntoa(*(in_addr*)e->h_addr_list[i]);
  return r;
}
HWND ctl(const char*cls,const char*text,DWORD style,int x,int y,int w,int h,int id=0){
  HWND c=CreateWindowA(cls,text,WS_CHILD|WS_VISIBLE|style,x,y,w,h,win,(HMENU)(INT_PTR)id,0,0);
  SendMessageA(c,WM_SETFONT,(WPARAM)GetStockObject(DEFAULT_GUI_FONT),1);return c;
}
LRESULT CALLBACK proc(HWND h,UINT m,WPARAM w,LPARAM l){
  if(m==WM_COMMAND){
    int id=LOWORD(w);
    if(id==1&&HIWORD(w)==CBN_SELCHANGE){resIdx=SendMessageA(cbRes,CB_GETCURSEL,0,0);save("res",std::to_string(resIdx));dirty=true;}
    if(id==2&&HIWORD(w)==CBN_SELCHANGE){int i=SendMessageA(cbFps,CB_GETCURSEL,0,0);fps=i==0?30:i==1?45:60;save("fps",std::to_string(fps));}
    if(id==3){vertical=IsDlgButtonChecked(h,3);save("vert",vertical?"1":"0");dirty=true;}
    if(id==4){touch=IsDlgButtonChecked(h,4);save("touch",touch?"1":"0");}
    if(id==5){quitting=true;say("Desligando...");SetTimer(h,1,1500,0);}
  }
  if(m==WM_CLOSE){
    ShowWindow(h,SW_HIDE);nid.uFlags=NIF_INFO;
    strcpy(nid.szInfoTitle,"AnyMonit");strcpy(nid.szInfo,"O app está em segundo plano e funcionando.");
    Shell_NotifyIconA(NIM_MODIFY,&nid);return 0;
  }
  if(m==WM_APP&&(l==WM_LBUTTONUP||l==WM_LBUTTONDBLCLK)){ShowWindow(h,SW_SHOW);SetForegroundWindow(h);}
  if(m==WM_TIMER||m==WM_ENDSESSION){setMonitor(false);Shell_NotifyIconA(NIM_DELETE,&nid);ExitProcess(0);}
  return DefWindowProcA(h,m,w,l);
}
int WINAPI WinMain(HINSTANCE hi,HINSTANCE,LPSTR,int){
  CreateMutexA(0,0,"AnyMonitOne");if(GetLastError()==ERROR_ALREADY_EXISTS)return 0;
  SetProcessDPIAware();
  WSADATA wd;WSAStartup(0x202,&wd);
  Gdiplus::GdiplusStartupInput gi;ULONG_PTR gt;Gdiplus::GdiplusStartup(&gt,&gi,0);
  sprintf(ini,"%s\\AnyMonit.ini",getenv("APPDATA"));
  std::random_device rd;sprintf(token,"%06u",(unsigned)(rd()%1000000));
  resIdx=std::stoi(load("res","0"))%3;fps=std::stoi(load("fps","60"));
  vertical=load("vert","1")=="1";touch=load("touch","0")=="1";
  WNDCLASSA wc={};wc.lpfnWndProc=proc;wc.hInstance=hi;wc.lpszClassName="AnyMonit";
  wc.hIcon=LoadIconA(hi,MAKEINTRESOURCEA(1));wc.hCursor=LoadCursor(0,IDC_ARROW);wc.hbrBackground=(HBRUSH)(COLOR_BTNFACE+1);
  RegisterClassA(&wc);
  win=CreateWindowA("AnyMonit","AnyMonit",WS_OVERLAPPED|WS_CAPTION|WS_SYSMENU|WS_MINIMIZEBOX,CW_USEDEFAULT,CW_USEDEFAULT,380,330,0,0,hi,0);
  string info="Token: "+string(token)+"     Porta: 5599\nIP (Wi-Fi): "+localIps();
  ctl("STATIC",info.c_str(),0,20,15,340,50);
  ctl("STATIC","Tamanho",0,20,78,80,20);cbRes=ctl("COMBOBOX","",CBS_DROPDOWNLIST,110,75,200,150,1);
  for(auto s:{"720 x 1600 (Moto G20)","540 x 1200 (leve)","1080 x 2400"})SendMessageA(cbRes,CB_ADDSTRING,0,(LPARAM)s);
  SendMessageA(cbRes,CB_SETCURSEL,resIdx,0);
  ctl("STATIC","FPS máximo",0,20,113,80,20);cbFps=ctl("COMBOBOX","",CBS_DROPDOWNLIST,110,110,200,150,2);
  for(auto s:{"30","45","60"})SendMessageA(cbFps,CB_ADDSTRING,0,(LPARAM)s);
  SendMessageA(cbFps,CB_SETCURSEL,fps==30?0:fps==45?1:2,0);
  chkV=ctl("BUTTON","Tela vertical",BS_AUTOCHECKBOX,20,145,200,22,3);
  chkT=ctl("BUTTON","Ativar touch",BS_AUTOCHECKBOX,20,170,200,22,4);
  CheckDlgButton(win,3,vertical);CheckDlgButton(win,4,touch);
  ctl("BUTTON","Desligar tela",0,20,205,140,32,5);
  status=ctl("STATIC","Aguardando o celular...",0,20,252,340,35);
  nid.cbSize=sizeof(nid);nid.hWnd=win;nid.uID=1;nid.uFlags=NIF_ICON|NIF_MESSAGE|NIF_TIP;
  nid.uCallbackMessage=WM_APP;nid.hIcon=wc.hIcon;strcpy(nid.szTip,"AnyMonit");
  Shell_NotifyIconA(NIM_ADD,&nid);
  ShowWindow(win,SW_SHOW);
  std::thread(server).detach();std::thread(cable).detach();
  MSG msg;while(GetMessageA(&msg,0,0,0)){TranslateMessage(&msg);DispatchMessageA(&msg);}
  return 0;
}

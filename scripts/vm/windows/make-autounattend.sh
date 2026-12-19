#!/bin/bash
# make-autounattend.sh (task rd47): write the autounattend.xml the Windows 11
# evaluation VM installs with.
#
# The answer file is deliberately plain: evaluation media only (never
# activated), a local account with no Microsoft account, auto-logon to the
# desktop, and a first-logon script that installs OpenSSH Server so the gate
# can reach the box. The capability route (Add-WindowsCapability
# OpenSSH.Server) hangs on this evaluation build's Windows Update state, so
# the first-logon script installs the pinned Win32-OpenSSH release zip from
# GitHub over the slirp WAN, exactly as proven on the live gate VM:
#   - install-sshd.ps1 generates no host keys and writes no sshd_config, so
#     the first-logon script runs ssh-keygen -A itself and seeds sshd_config
#     from the release's sshd_config_default. ssh-keygen runs as the logon
#     user, so the host keys come out owned by that user while the sshd
#     service runs as LocalSystem; sshd then refuses every key ("UNPROTECTED
#     PRIVATE KEY FILE") and exits (1067). The script re-owns the keys to
#     SYSTEM and drops the user's ACE.
#   - two Block firewall rules named sshd (seen on the live VM; install-sshd.ps1
#     creates no rules itself - the likely source is the cancelled Windows
#     Security prompt flow) outrank any later allow rule, so inbound sshd stays
#     dead; the script deletes them and adds one allow rule for the sshd.exe
#     program before starting it.
# The hardware checks of the evaluation media are covered
# two ways: the VM really runs a swtpm TPM 2.0 (start-windows-vm.sh), and the
# LabConfig bypass keys are set anyway because SeaBIOS offers no Secure Boot.
# The disk is wiped and repartitioned by the answer file itself (MBR, because
# the VM boots through SeaBIOS).
#
# Usage: make-autounattend.sh OUT.xml
set -eu

OUT=${1:?usage: make-autounattend.sh OUT.xml}
ACCOUNT=rd47
PASSWORD=Rd47-gate-Passw0rd
COMPUTER_NAME=rd47win
IMAGE_NAME="Windows 11 Enterprise Evaluation"

cat >"$OUT" <<XML
<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
    <settings pass="windowsPE">
        <component name="Microsoft-Windows-International-Core-WinPE" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <SetupUILanguage>
                <UILanguage>en-US</UILanguage>
            </SetupUILanguage>
            <InputLocale>0409:00000409</InputLocale>
            <SystemLocale>en-US</SystemLocale>
            <UILanguage>en-US</UILanguage>
            <UserLocale>en-US</UserLocale>
        </component>
        <component name="Microsoft-Windows-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <RunSynchronous>
                <RunSynchronousCommand wcm:action="add">
                    <Order>1</Order>
                    <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassTPMCheck /t REG_DWORD /d 1 /f</Path>
                    <Description>The VM carries a swtpm TPM 2.0; keep the check from blocking the evaluation install anyway</Description>
                </RunSynchronousCommand>
                <RunSynchronousCommand wcm:action="add">
                    <Order>2</Order>
                    <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassSecureBootCheck /t REG_DWORD /d 1 /f</Path>
                    <Description>SeaBIOS offers no Secure Boot and the evaluation install does not need one</Description>
                </RunSynchronousCommand>
                <RunSynchronousCommand wcm:action="add">
                    <Order>3</Order>
                    <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassRAMCheck /t REG_DWORD /d 1 /f</Path>
                    <Description>Insurance for the RAM check</Description>
                </RunSynchronousCommand>
                <RunSynchronousCommand wcm:action="add">
                    <Order>4</Order>
                    <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassCPUCheck /t REG_DWORD /d 1 /f</Path>
                    <Description>Insurance for the CPU check</Description>
                </RunSynchronousCommand>
            </RunSynchronous>
            <DiskConfiguration>
                <Disk wcm:action="add">
                    <DiskID>0</DiskID>
                    <WillWipeDisk>true</WillWipeDisk>
                    <CreatePartitions>
                        <CreatePartition wcm:action="add">
                            <Order>1</Order>
                            <Type>Primary</Type>
                            <Size>350</Size>
                        </CreatePartition>
                        <CreatePartition wcm:action="add">
                            <Order>2</Order>
                            <Type>Primary</Type>
                            <Extend>true</Extend>
                        </CreatePartition>
                    </CreatePartitions>
                    <ModifyPartitions>
                        <ModifyPartition wcm:action="add">
                            <Order>1</Order>
                            <PartitionID>1</PartitionID>
                            <Active>true</Active>
                            <Format>NTFS</Format>
                            <Label>System</Label>
                        </ModifyPartition>
                        <ModifyPartition wcm:action="add">
                            <Order>2</Order>
                            <PartitionID>2</PartitionID>
                            <Format>NTFS</Format>
                            <Label>Windows</Label>
                        </ModifyPartition>
                    </ModifyPartitions>
                </Disk>
                <WillShowUI>Never</WillShowUI>
            </DiskConfiguration>
            <ImageInstall>
                <OSImage>
                    <InstallFrom>
                        <MetaData wcm:action="add">
                            <Key>/IMAGE/NAME</Key>
                            <Value>${IMAGE_NAME}</Value>
                        </MetaData>
                    </InstallFrom>
                    <InstallTo>
                        <DiskID>0</DiskID>
                        <PartitionID>2</PartitionID>
                    </InstallTo>
                    <WillShowUI>Never</WillShowUI>
                </OSImage>
            </ImageInstall>
            <UserData>
                <AcceptEula>true</AcceptEula>
            </UserData>
        </component>
    </settings>
    <settings pass="specialize">
        <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <ComputerName>${COMPUTER_NAME}</ComputerName>
        </component>
    </settings>
    <settings pass="oobeSystem">
        <component name="Microsoft-Windows-International-Core" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <InputLocale>0409:00000409</InputLocale>
            <SystemLocale>en-US</SystemLocale>
            <UILanguage>en-US</UILanguage>
            <UserLocale>en-US</UserLocale>
        </component>
        <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <OOBE>
                <HideEULAPage>true</HideEULAPage>
                <HideLocalAccountScreen>true</HideLocalAccountScreen>
                <HideOEMRegistrationScreen>true</HideOEMRegistrationScreen>
                <HideOnlineAccountScreens>true</HideOnlineAccountScreens>
                <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>
                <NetworkLocation>Work</NetworkLocation>
                <ProtectYourPC>3</ProtectYourPC>
            </OOBE>
            <UserAccounts>
                <LocalAccounts>
                    <LocalAccount wcm:action="add">
                        <Name>${ACCOUNT}</Name>
                        <Group>administrators</Group>
                        <Description>rhYdesk gate account</Description>
                        <Password>
                            <Value>${PASSWORD}</Value>
                            <PlainText>true</PlainText>
                        </Password>
                    </LocalAccount>
                </LocalAccounts>
            </UserAccounts>
            <AutoLogon>
                <Enabled>true</Enabled>
                <LogonCount>1</LogonCount>
                <Username>${ACCOUNT}</Username>
                <Password>
                    <Value>${PASSWORD}</Value>
                    <PlainText>true</PlainText>
                </Password>
            </AutoLogon>
            <FirstLogonCommands>
                <SynchronousCommand wcm:action="add">
                    <Order>1</Order>
                    <CommandLine>cmd /c "if not exist C:\rd47 mkdir C:\rd47 &amp; echo RD47_WINDOWS_READY&gt;COM1"</CommandLine>
                    <Description>Signal the gate over the serial line that the desktop has logged in</Description>
                </SynchronousCommand>
                <SynchronousCommand wcm:action="add">
                    <Order>2</Order>
                    <CommandLine>powershell -NoProfile -ExecutionPolicy Bypass -Command "Start-Transcript -Path C:\rd47\firstlogon.log; curl.exe -L --fail -o C:\rd47\openssh.zip https://github.com/PowerShell/Win32-OpenSSH/releases/download/10.4.0.0p1-Preview/OpenSSH-Win64.zip; if (\$LASTEXITCODE -ne 0) { throw 'curl failed' }; Expand-Archive -Path C:\rd47\openssh.zip -DestinationPath C:\rd47\ossh -Force; Move-Item -Path C:\rd47\ossh\OpenSSH-Win64 -Destination 'C:\Program Files\OpenSSH'; &amp; 'C:\Program Files\OpenSSH\install-sshd.ps1'; New-Item -ItemType Directory -Force -Path 'C:\ProgramData\ssh' | Out-Null; &amp; 'C:\Program Files\OpenSSH\ssh-keygen.exe' -A; if (-not (Test-Path 'C:\ProgramData\ssh\sshd_config')) { Copy-Item 'C:\Program Files\OpenSSH\sshd_config_default' 'C:\ProgramData\ssh\sshd_config' }; Get-ChildItem 'C:\ProgramData\ssh\ssh_host_*_key' | ForEach-Object { icacls \$_.FullName /setowner 'NT AUTHORITY\SYSTEM' | Out-Null; icacls \$_.FullName /remove '${COMPUTER_NAME^^}\\${ACCOUNT}' | Out-Null }; Add-Content -Path C:\ProgramData\ssh\sshd_config -Value 'PasswordAuthentication yes'; netsh advfirewall firewall delete rule name=sshd | Out-Null; netsh advfirewall firewall add rule name=RD47sshd dir=in action=allow program='C:\Program Files\OpenSSH\sshd.exe' profile=any | Out-Null; Set-Service sshd -StartupType Automatic; Start-Service sshd; Stop-Transcript"</CommandLine>
                    <Description>Install the pinned Win32-OpenSSH release over the slirp WAN (the Add-WindowsCapability route hangs on this eval build's Windows Update state), generate the host keys the installer never creates, seed sshd_config, re-own the keys to SYSTEM so the LocalSystem service can load them, replace the installer's Block firewall rules with one allow rule for sshd.exe, and start sshd; transcript to C:\rd47\firstlogon.log</Description>
                </SynchronousCommand>
                <SynchronousCommand wcm:action="add">
                    <Order>3</Order>
                    <CommandLine>cmd /c "sc query sshd | findstr RUNNING &gt;nul &amp;&amp; echo RD47_SSHD_UP&gt;COM1 || echo RD47_SSHD_DOWN&gt;COM1"</CommandLine>
                    <Description>Signal the gate over the serial line whether sshd ended up running</Description>
                </SynchronousCommand>
            </FirstLogonCommands>
        </component>
    </settings>
</unattend>
XML

echo "wrote $OUT"
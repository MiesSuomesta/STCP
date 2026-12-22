# Secure TCP Protocol (STCP) — Commercial License Agreement

Version 1.5 — 2026-12-22
Copyright © 2021–2026 Lauri Jakku / Paxsudos IT
Website: https://paxsudos.fi
Licensing: licensing@paxsudos.fi

## 1. Parties, acceptance and scope

This Commercial License Agreement ("Agreement") is between Lauri Jakku,
trading as Paxsudos IT ("Licensor"), and the individual or organization
identified in an accepted commercial order or separately signed license
agreement ("Licensee").

This Agreement governs only Proprietary STCP Materials identified in the
accepted order: software, STCP Core, source code, binaries, tools and
documentation for which Paxsudos IT holds the necessary licensing rights
and which are expressly provided under this Commercial License.

The Agreement becomes effective upon the parties' acceptance of a
commercial order incorporating these terms, or upon signature of a
separate agreement. A commercial order identifies the licensed materials,
authorized use, fees, quantity limits, applicable term and any additional
services. The Licensee must be given these terms and material order
conditions before acceptance.

Nothing in this Agreement replaces, terminates or restricts a license
already granted under the GNU GPL or another open-source license.
Section 2 prevails over any conflicting proprietary license condition.

## 2. STCP Core dual licensing, Linux implementation and open-source rights

Paxsudos IT-owned STCP Core Rust source code and associated Core
implementation code for which Paxsudos IT holds the necessary rights are
available under GPL-2.0-only, with this Commercial License available as
an alternative (LicenseRef-STCP-Commercial) where expressly agreed.
Commercial and non-commercial use under GPLv2 does not require acceptance
of this Agreement or payment of any proprietary license fee. The terms
below govern only the separately accepted commercial licensing path.
Third-party licenses and GPL obligations for combined works remain intact.

The Paxsudos IT-authored STCP Linux kernel implementation, including the
STCP kernel module (stcp.ko), corresponding C and Rust source code and
Paxsudos IT-authored shared implementation code incorporated into the
kernel implementation, is licensed under the GNU General Public License,
version 2 only (GPL-2.0-only), as set out in the STCP project license.

This applies equally to Raspberry Pi (ARM/AArch64), x86/x86-64 and other
supported Linux architectures. Existing third-party licenses and notices
remain applicable. The GPL grant covers only material for which Paxsudos
IT has the requisite rights. The GPL governs distribution of a
GPL-covered combined work wherever required.

A recipient may use, copy, modify and distribute GPL-covered STCP code
for any purpose, including commercial purposes, subject to GPLv2.
No paid developer seat, commercial deployment license, royalty, device
fee, proprietary license key, registration or online activation is
required to exercise these rights.

If the Licensee distributes a GPL-covered binary or modified version,
the Licensee must fulfill the terms of GPLv2, including provision of
complete corresponding machine-readable source and applicable build and
installation scripts by a method permitted under GPLv2 section 3.
The GPL itself governs the rights of recipients of those distributions.
Use or internal modification without distribution does not, by itself,
require publication of source code.

Fees may be agreed for the supply of software copies, optional support,
integration, maintenance, certification services and separately licensed
proprietary components. No such fee or service agreement is a condition
for exercising independent GPL rights.

An independent user-space program is not subject to the kernel GPL
solely because it uses ordinary Linux system calls or properly licensed
user-space APIs. The Linux syscall exception is limited to material that
actually carries the exception, not kernel modules in general. Other
forms of incorporation or linkage must be assessed under the actual
licenses and facts.

Paxsudos IT may grant an alternative commercial license for code it owns
or controls. That license cannot authorize proprietary redistribution of
third-party GPL-only code or waive the GPL obligations of a combined
work containing such code. GPL rights previously granted for a copy
remain in effect under the GPL, regardless of this Agreement's term.

The full GNU GPL version 2 license is reproduced in Appendix A.

## 3. Commercial license grant

Subject to payment of the agreed fees and compliance with this Agreement,
Paxsudos IT grants the Licensee a non-exclusive right to use the
Proprietary STCP Materials within the scope of the accepted commercial
order. The grant may include one or more of the following license types.

### 3.1 Developer License

Each developer accessing the covered proprietary STCP Core or source code
must be assigned an authorized developer seat.

The Developer License permits development, testing, modification,
compilation and integration of the covered materials for the licensed
commercial project, including creation of the Licensee's own proprietary
software. It does not automatically authorize production deployment,
commercial distribution or sublicensing of proprietary STCP runtime
components.

### 3.2 Pilot License

A Pilot License permits the agreed limited pilot deployment of the
covered Proprietary STCP Materials under the device, deployment,
operating-environment and time limits stated in the accepted order.
It does not automatically grant production or further distribution
rights after the pilot.

### 3.3 Deployment and Distribution License

When the accepted order grants deployment rights, the Licensee may use
the covered Proprietary STCP Materials in production, including within
its own business systems or agreed end-user products, within the
specified device or deployment scope.

Where the order expressly grants distribution rights, the Licensee may
redistribute the designated proprietary runtime components, in the agreed
form and in combination with the Licensee's product, to authorized end
users. End-user usage rights shall be limited to the agreed product's
operation, except where applicable open-source licenses grant broader
rights.

Distribution of proprietary STCP Core source code, standalone development
tools, source-level sublicenses or other proprietary materials is not
authorized unless expressly agreed.

Developer seats and device or deployment limits apply only to the
separately licensed proprietary materials. GPL-covered or other
open-source software is not subject to those limits under this Agreement.

## 4. Commercial order and fees

The accepted order or signed agreement specifies:

- Licensee identity and covered product, version or release scope.
- License type: Developer, Pilot, Deployment, Distribution, or a
  combination of these.
- Number of authorized developer seats and/or the agreed unit of
  deployment, device count, distribution scope or other applicable limit.
- Authorized territory or operating environment, if a limit is agreed.
- License duration (fixed-term or perpetual), renewal conditions, if any,
  and any agreed post-expiration or end-user rights.
- Fees, currency, applicable taxes, invoicing and payment terms.
- Any additional maintenance, support, update or service-level commitment.

A commercial license is not automatically renewed and does not create
unspecified usage rights. Renewal, additional licensed units and scope
changes must be agreed in accordance with the customer's accepted order.

No fee, audit obligation or usage restriction is imposed by this
Agreement on the exercise of independent rights under an open-source
license.

Where the accepted order is silent on a limit that is essential to the
intended proprietary deployment, the parties shall clarify that scope
before the relevant deployment or distribution.

## 5. Authorized users and proprietary license conditions

The Licensee may authorize its employees and contracted developers to
use the covered proprietary materials on its behalf within the agreed
seat limits, provided those persons act within the authorized scope and
are bound by appropriate protections for non-public proprietary material.

Except to the extent expressly authorized in the accepted order or
permitted by mandatory law, the Licensee may not:

- Sell, transfer, sublicense or distribute proprietary STCP materials
  beyond the agreed scope.
- Make the non-public proprietary STCP Core or source code available to
  unauthorized third parties.
- Use proprietary materials outside the agreed developer, pilot,
  deployment or distribution scope.
- Remove applicable copyright or license notices.
- Defeat a proprietary license validation mechanism for the purpose of
  obtaining unauthorized access to proprietary functionality or services.

These conditions do not restrict copying, modification, redistribution,
reverse engineering or other rights actually granted under an applicable
open-source license. They also do not limit statutory rights concerning
interoperability, backup copies, observation, study, testing, or other
non-waivable rights.

Any license verification mechanism for proprietary components shall be
distinguished from the GPL-covered implementation. The GPL license
grant is not conditional on purchasing a proprietary key or enrolling
in a proprietary licensing service.

## 6. Third-party software and platform-specific licenses

Third-party components remain subject to their own licenses. Such
components may include the Linux kernel, headers and modules, Raspberry
Pi OS and firmware, Zephyr RTOS and its modules, Nordic Semiconductor
nRF Connect SDK and associated libraries or firmware, Rust dependencies,
cryptographic and compression implementations, build tools and other
bundled or linked software.

Zephyr is primarily Apache-2.0-licensed. Other Zephyr components and
Nordic SDK components may have different or additional conditions.
Their original copyright, license texts, notices, attribution and any
source or platform requirements remain applicable.

The Licensee must meet the conditions of each third-party component
that it uses or distributes. For GPL-covered Linux builds, all code
incorporated into a GPLv2-only combined work must be licensable under
compatible terms or valid additional permissions. Apache-2.0-only code
is not generally compatible with GPL-2.0-only. If a rights holder provides
a genuine compatible alternative license, the appropriate alternative
may be selected and documented.

Applicable component licenses and SPDX file identifiers govern the
actual software in the supplied release. This Agreement does not
relicense third-party software or claim that all listed components are
present in every release.

## 7. Intellectual property and confidentiality

Paxsudos IT retains rights in its pre-existing and independently
developed proprietary material. The Licensee retains rights in its
own independently developed products and code, subject to the
applicable terms for included STCP and third-party material.

The Licensee may retain and use copies of the Proprietary STCP Materials
necessary to exercise the granted commercial rights. Material expressly
provided as non-public or confidential must be protected against
unauthorized disclosure with reasonable care, unless it is lawfully
public, independently developed, lawfully obtained without a
confidentiality duty, or must be disclosed under applicable law.

Confidentiality does not apply to material disclosed under an
open-source license in a manner that would interfere with exercise
of the recipient's rights under that license.

No trademark endorsement, branding partnership or implied certification
is granted. Lawful identification and required attribution are permitted.
No broader intellectual property rights are granted except as expressly
stated or as provided by mandatory law or an applicable component license.

## 8. Maintenance, security updates and support

Updates, technical support, development assistance, certification,
service levels or other professional services are included only to
the extent specified in the accepted order or a separate written
service agreement.

Paxsudos IT does not guarantee uninterrupted operation, immunity to
vulnerabilities, suitability for every network or hardware configuration,
or compliance of the Licensee's final product with a particular
regulation or certification scheme merely by supplying STCP.

The Licensee is responsible for integration, validation and suitability
assessment for its intended use. The parties may agree on additional
test, support, acceptance or security obligations.

## 9. Duration and termination

The proprietary license remains valid for the duration stated in the
accepted order, subject to the Agreement. Either party may terminate
the affected proprietary license for the other party's material breach
that remains unremedied within a reasonable period after written notice,
where remedy is possible.

On expiry or termination, the Licensee must stop use and unauthorized
distribution of the affected Proprietary STCP Materials, except for
rights that survive under the accepted order or applicable law.
Confidentiality and accrued payment obligations survive as applicable.

Any separate authorized end-user rights that survive expiry or
termination must be stated in the accepted order or distribution
agreement.

Termination under this section does not terminate rights obtained
under GPLv2 or another open-source license, which remain governed by
their own terms. No previous irrevocable open-source grant is withdrawn.
Rights validly acquired under an earlier proprietary license are not
retroactively revoked by publication of this version.

## 10. Warranties and liability

For GPL-covered software, the GPLv2 warranty and liability provisions
apply.

Except for commitments expressly made in writing or required by law,
the Proprietary STCP Materials are provided as is. Paxsudos IT does
not warrant that the software is error-free, uninterrupted, compatible
with every platform, secure against every threat, or fit for a
particular purpose.

To the extent permitted by applicable law, neither party is liable
for indirect or consequential loss arising under this Agreement,
unless otherwise expressly agreed. Any additional liability allocation
or cap may be specified in a separately negotiated commercial agreement.

Nothing excludes or limits liability for intentional misconduct, gross
negligence or any liability or remedy that cannot lawfully be excluded
or limited. Mandatory consumer or other statutory rights are unaffected.

## 11. Applicable law and contract order

Finnish law governs these proprietary license terms, without prejudice
to mandatory applicable law, including any consumer protections.
Disputes shall be submitted to a competent court according to applicable
jurisdiction rules unless a different lawful procedure has been agreed
in writing.

A separately signed agreement or accepted commercial order governs the
commercial scope, fees and expressly agreed deviations from these
standard proprietary terms. No agreement or order overrides Section 2
or applicable third-party/open-source license obligations.

If any proprietary term is held invalid or unenforceable, the remaining
terms continue to apply to the extent permitted by law.

## Appendix A — GNU General Public License, version 2

The following is the complete, unmodified GNU GPLv2 license text. It
governs the GPL-covered portions described in Section 2. It does not
automatically relicense unrelated proprietary material.

                    GNU GENERAL PUBLIC LICENSE
                       Version 2, June 1991

 Copyright (C) 1989, 1991 Free Software Foundation, Inc.,
 <https://fsf.org/>
 Everyone is permitted to copy and distribute verbatim copies
 of this license document, but changing it is not allowed.

                            Preamble

  The licenses for most software are designed to take away your
freedom to share and change it.  By contrast, the GNU General Public
License is intended to guarantee your freedom to share and change free
software--to make sure the software is free for all its users.  This
General Public License applies to most of the Free Software
Foundation's software and to any other program whose authors commit to
using it.  (Some other Free Software Foundation software is covered by
the GNU Lesser General Public License instead.)  You can apply it to
your programs, too.

  When we speak of free software, we are referring to freedom, not
price.  Our General Public Licenses are designed to make sure that you
have the freedom to distribute copies of free software (and charge for
this service if you wish), that you receive source code or can get it
if you want it, that you can change the software or use pieces of it
in new free programs; and that you know you can do these things.

  To protect your rights, we need to make restrictions that forbid
anyone to deny you these rights or to ask you to surrender the rights.
These restrictions translate to certain responsibilities for you if you
distribute copies of the software, or if you modify it.

  For example, if you distribute copies of such a program, whether
gratis or for a fee, you must give the recipients all the rights that
you have.  You must make sure that they, too, receive or can get the
source code.  And you must show them these terms so they know their
rights.

  We protect your rights with two steps: (1) copyright the software, and
(2) offer you this license which gives you legal permission to copy,
distribute and/or modify the software.

  Also, for each author's protection and ours, we want to make certain
that everyone understands that there is no warranty for this free
software.  If the software is modified by someone else and passed on, we
want its recipients to know that what they have is not the original, so
that any problems introduced by others will not reflect on the original
authors' reputations.

  Finally, any free program is threatened constantly by software
patents.  We wish to avoid the danger that redistributors of a free
program will individually obtain patent licenses, in effect making the
program proprietary.  To prevent this, we have made it clear that any
patent must be licensed for everyone's free use or not licensed at all.

  The precise terms and conditions for copying, distribution and
modification follow.

                    GNU GENERAL PUBLIC LICENSE
   TERMS AND CONDITIONS FOR COPYING, DISTRIBUTION AND MODIFICATION

  0. This License applies to any program or other work which contains
a notice placed by the copyright holder saying it may be distributed
under the terms of this General Public License.  The "Program", below,
refers to any such program or work, and a "work based on the Program"
means either the Program or any derivative work under copyright law:
that is to say, a work containing the Program or a portion of it,
either verbatim or with modifications and/or translated into another
language.  (Hereinafter, translation is included without limitation in
the term "modification".)  Each licensee is addressed as "you".

Activities other than copying, distribution and modification are not
covered by this License; they are outside its scope.  The act of
running the Program is not restricted, and the output from the Program
is covered only if its contents constitute a work based on the
Program (independent of having been made by running the Program).
Whether that is true depends on what the Program does.

  1. You may copy and distribute verbatim copies of the Program's
source code as you receive it, in any medium, provided that you
conspicuously and appropriately publish on each copy an appropriate
copyright notice and disclaimer of warranty; keep intact all the
notices that refer to this License and to the absence of any warranty;
and give any other recipients of the Program a copy of this License
along with the Program.

You may charge a fee for the physical act of transferring a copy, and
you may at your option offer warranty protection in exchange for a fee.

  2. You may modify your copy or copies of the Program or any portion
of it, thus forming a work based on the Program, and copy and
distribute such modifications or work under the terms of Section 1
above, provided that you also meet all of these conditions:

    a) You must cause the modified files to carry prominent notices
    stating that you changed the files and the date of any change.

    b) You must cause any work that you distribute or publish, that in
    whole or in part contains or is derived from the Program or any
    part thereof, to be licensed as a whole at no charge to all third
    parties under the terms of this License.

    c) If the modified program normally reads commands interactively
    when run, you must cause it, when started running for such
    interactive use in the most ordinary way, to print or display an
    announcement including an appropriate copyright notice and a
    notice that there is no warranty (or else, saying that you provide
    a warranty) and that users may redistribute the program under
    these conditions, and telling the user how to view a copy of this
    License.  (Exception: if the Program itself is interactive but
    does not normally print such an announcement, your work based on
    the Program is not required to print an announcement.)

These requirements apply to the modified work as a whole.  If
identifiable sections of that work are not derived from the Program,
and can be reasonably considered independent and separate works in
themselves, then this License, and its terms, do not apply to those
sections when you distribute them as separate works.  But when you
distribute the same sections as part of a whole which is a work based
on the Program, the distribution of the whole must be on the terms of
this License, whose permissions for other licensees extend to the
entire whole, and thus to each and every part regardless of who wrote it.

Thus, it is not the intent of this section to claim rights or contest
your rights to work written entirely by you; rather, the intent is to
exercise the right to control the distribution of derivative or
collective works based on the Program.

In addition, mere aggregation of another work not based on the Program
with the Program (or with a work based on the Program) on a volume of
a storage or distribution medium does not bring the other work under
the scope of this License.

  3. You may copy and distribute the Program (or a work based on it,
under Section 2) in object code or executable form under the terms of
Sections 1 and 2 above provided that you also do one of the following:

    a) Accompany it with the complete corresponding machine-readable
    source code, which must be distributed under the terms of Sections
    1 and 2 above on a medium customarily used for software interchange; or,

    b) Accompany it with a written offer, valid for at least three
    years, to give any third party, for a charge no more than your
    cost of physically performing source distribution, a complete
    machine-readable copy of the corresponding source code, to be
    distributed under the terms of Sections 1 and 2 above on a medium
    customarily used for software interchange; or,

    c) Accompany it with the information you received as to the offer
    to distribute corresponding source code.  (This alternative is
    allowed only for noncommercial distribution and only if you
    received the program in object code or executable form with such
    an offer, in accord with Subsection b above.)

The source code for a work means the preferred form of the work for
making modifications to it.  For an executable work, complete source
code means all the source code for all modules it contains, plus any
associated interface definition files, plus the scripts used to
control compilation and installation of the executable.  However, as a
special exception, the source code distributed need not include
anything that is normally distributed (in either source or binary
form) with the major components (compiler, kernel, and so on) of the
operating system on which the executable runs, unless that component
itself accompanies the executable.

If distribution of executable or object code is made by offering
access to copy from a designated place, then offering equivalent
access to copy the source code from the same place counts as
distribution of the source code, even though third parties are not
compelled to copy the source along with the object code.

  4. You may not copy, modify, sublicense, or distribute the Program
except as expressly provided under this License.  Any attempt
otherwise to copy, modify, sublicense or distribute the Program is
void, and will automatically terminate your rights under this License.
However, parties who have received copies, or rights, from you under
this License will not have their licenses terminated so long as such
parties remain in full compliance.

  5. You are not required to accept this License, since you have not
signed it.  However, nothing else grants you permission to modify or
distribute the Program or its derivative works.  These actions are
prohibited by law if you do not accept this License.  Therefore, by
modifying or distributing the Program (or any work based on the
Program), you indicate your acceptance of this License to do so, and
all its terms and conditions for copying, distributing or modifying
the Program or works based on it.

  6. Each time you redistribute the Program (or any work based on the
Program), the recipient automatically receives a license from the
original licensor to copy, distribute or modify the Program subject to
these terms and conditions.  You may not impose any further
restrictions on the recipients' exercise of the rights granted herein.
You are not responsible for enforcing compliance by third parties to
this License.

  7. If, as a consequence of a court judgment or allegation of patent
infringement or for any other reason (not limited to patent issues),
conditions are imposed on you (whether by court order, agreement or
otherwise) that contradict the conditions of this License, they do not
excuse you from the conditions of this License.  If you cannot
distribute so as to satisfy simultaneously your obligations under this
License and any other pertinent obligations, then as a consequence you
may not distribute the Program at all.  For example, if a patent
license would not permit royalty-free redistribution of the Program by
all those who receive copies directly or indirectly through you, then
the only way you could satisfy both it and this License would be to
refrain entirely from distribution of the Program.

If any portion of this section is held invalid or unenforceable under
any particular circumstance, the balance of the section is intended to
apply and the section as a whole is intended to apply in other
circumstances.

It is not the purpose of this section to induce you to infringe any
patents or other property right claims or to contest validity of any
such claims; this section has the sole purpose of protecting the
integrity of the free software distribution system, which is
implemented by public license practices.  Many people have made
generous contributions to the wide range of software distributed
through that system in reliance on consistent application of that
system; it is up to the author/donor to decide if he or she is willing
to distribute software through any other system and a licensee cannot
impose that choice.

This section is intended to make thoroughly clear what is believed to
be a consequence of the rest of this License.

  8. If the distribution and/or use of the Program is restricted in
certain countries either by patents or by copyrighted interfaces, the
original copyright holder who places the Program under this License
may add an explicit geographical distribution limitation excluding
those countries, so that distribution is permitted only in or among
countries not thus excluded.  In such case, this License incorporates
the limitation as if written in the body of this License.

  9. The Free Software Foundation may publish revised and/or new versions
of the General Public License from time to time.  Such new versions will
be similar in spirit to the present version, but may differ in detail to
address new problems or concerns.

Each version is given a distinguishing version number.  If the Program
specifies a version number of this License which applies to it and "any
later version", you have the option of following the terms and conditions
either of that version or of any later version published by the Free
Software Foundation.  If the Program does not specify a version number of
this License, you may choose any version ever published by the Free Software
Foundation.

  10. If you wish to incorporate parts of the Program into other free
programs whose distribution conditions are different, write to the author
to ask for permission.  For software which is copyrighted by the Free
Software Foundation, write to the Free Software Foundation; we sometimes
make exceptions for this.  Our decision will be guided by the two goals
of preserving the free status of all derivatives of our free software and
of promoting the sharing and reuse of software generally.

                            NO WARRANTY

  11. BECAUSE THE PROGRAM IS LICENSED FREE OF CHARGE, THERE IS NO WARRANTY
FOR THE PROGRAM, TO THE EXTENT PERMITTED BY APPLICABLE LAW.  EXCEPT WHEN
OTHERWISE STATED IN WRITING THE COPYRIGHT HOLDERS AND/OR OTHER PARTIES
PROVIDE THE PROGRAM "AS IS" WITHOUT WARRANTY OF ANY KIND, EITHER EXPRESSED
OR IMPLIED, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE.  THE ENTIRE RISK AS
TO THE QUALITY AND PERFORMANCE OF THE PROGRAM IS WITH YOU.  SHOULD THE
PROGRAM PROVE DEFECTIVE, YOU ASSUME THE COST OF ALL NECESSARY SERVICING,
REPAIR OR CORRECTION.

  12. IN NO EVENT UNLESS REQUIRED BY APPLICABLE LAW OR AGREED TO IN WRITING
WILL ANY COPYRIGHT HOLDER, OR ANY OTHER PARTY WHO MAY MODIFY AND/OR
REDISTRIBUTE THE PROGRAM AS PERMITTED ABOVE, BE LIABLE TO YOU FOR DAMAGES,
INCLUDING ANY GENERAL, SPECIAL, INCIDENTAL OR CONSEQUENTIAL DAMAGES ARISING
OUT OF THE USE OR INABILITY TO USE THE PROGRAM (INCLUDING BUT NOT LIMITED
TO LOSS OF DATA OR DATA BEING RENDERED INACCURATE OR LOSSES SUSTAINED BY
YOU OR THIRD PARTIES OR A FAILURE OF THE PROGRAM TO OPERATE WITH ANY OTHER
PROGRAMS), EVEN IF SUCH HOLDER OR OTHER PARTY HAS BEEN ADVISED OF THE
POSSIBILITY OF SUCH DAMAGES.

                     END OF TERMS AND CONDITIONS

            How to Apply These Terms to Your New Programs

  If you develop a new program, and you want it to be of the greatest
possible use to the public, the best way to achieve this is to make it
free software which everyone can redistribute and change under these terms.

  To do so, attach the following notices to the program.  It is safest
to attach them to the start of each source file to most effectively
convey the exclusion of warranty; and each file should have at least
the "copyright" line and a pointer to where the full notice is found.

    <one line to give the program's name and a brief idea of what it does.>
    Copyright (C) <year>  <name of author>

    This program is free software; you can redistribute it and/or modify
    it under the terms of the GNU General Public License as published by
    the Free Software Foundation; either version 2 of the License, or
    (at your option) any later version.

    This program is distributed in the hope that it will be useful,
    but WITHOUT ANY WARRANTY; without even the implied warranty of
    MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
    GNU General Public License for more details.

    You should have received a copy of the GNU General Public License along
    with this program; if not, see <https://www.gnu.org/licenses/>.

Also add information on how to contact you by electronic and paper mail.

If the program is interactive, make it output a short notice like this
when it starts in an interactive mode:

    Gnomovision version 69, Copyright (C) year name of author
    Gnomovision comes with ABSOLUTELY NO WARRANTY; for details type `show w'.
    This is free software, and you are welcome to redistribute it
    under certain conditions; type `show c' for details.

The hypothetical commands `show w' and `show c' should show the appropriate
parts of the General Public License.  Of course, the commands you use may
be called something other than `show w' and `show c'; they could even be
mouse-clicks or menu items--whatever suits your program.

You should also get your employer (if you work as a programmer) or your
school, if any, to sign a "copyright disclaimer" for the program, if
necessary.  Here is a sample; alter the names:

  Yoyodyne, Inc., hereby disclaims all copyright interest in the program
  `Gnomovision' (which makes passes at compilers) written by James Hacker.

  <signature of Moe Ghoul>, 1 April 1989
  Moe Ghoul, President of Vice

This General Public License does not permit incorporating your program into
proprietary programs.  If your program is a subroutine library, you may
consider it more useful to permit linking proprietary applications with the
library.  If this is what you want to do, use the GNU Lesser General
Public License instead of this License.

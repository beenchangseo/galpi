// 정답 쪽(Java): javac 가 호출마다 부르는 이름을 어느 선언으로 풀었는지, import 마다 어느 파일이나 폴더로 풀었는지 낸다
// (docs/design.md 2절 "호출 연결의 측정", 3절 "측정").
// 사용: java Truth <저장소 폴더> <결과 앞머리> [클래스 경로]     measure/truth-java.sh 가 컨테이너 안에서 돌린다.
//
//	<앞머리>.truth.jsonl    호출하는 곳마다 한 줄. truth-go 와 같은 꼴이라 calls-compare.mjs 가 그대로 읽는다.
//	    파일(f), 줄(l), 이름(n), 이름만으로 불렀는지(x), 언제나 0(j), 답이 있는지(r), 저장소 밖 선언이 있는지(o), 선언들(d).
//	    선언은 [파일, 이름, 줄, 종류, 정의인가, 선언의 첫 줄, 끝 줄, 언제나 0] 이고 저장소 안의 것만 적는다.
//	<앞머리>.imports.jsonl  import 선언마다 한 줄. prototypes/import-resolve/compare.mjs 가 읽는 정답의 꼴이다.
//	    소스 뿌리(project), 파일(file), 적힌 이름(spec, static 이면 앞에 "static "), 대상(target), javac 가 그 타입이나 패키지를 찾았는지(r).
//	    대상은 이름이 타입을 가리키면 그 타입을 적은 파일이다(import a.b.C, import static a.B.m, import static a.B.*, import a.B.*).
//	    패키지를 가리키면(import a.b.*) 그 패키지의 읽은 파일이 있는 폴더다. 폴더가 여럿이면 폴더마다 한 줄이다. 저장소 밖이면 null 이다.
//	<앞머리>.files.jsonl    디스크의 .java 파일마다 한 줄: 소스 뿌리(project, 정하지 못했으면 null), 파일(file), javac 가 읽지 않은 까닭(why, 읽었으면 "").
//	표준 오류: 요약, 읽지 않은 파일의 까닭별 수, 답이 없는 자리의 까닭별 수와 몰랐던 타입을 들여온 패키지별 수.
//
// 경로는 모두 저장소 폴더 기준이고 저장소 폴더 자체는 "." 이다. 줄은 줄바꿈 문자(\n)만 센다.
//
// 호출하는 곳을 세는 계약. Java 규칙 파일은 이 계약과 같은 자리를 같은 열쇠로 적어야 한다.
//
//  1. MethodInvocationTree 하나가 한 자리다. 부르는 식은 이름 하나(f(), x=1)거나 선택 식(a.f(), T.f(), this.f(), super.f(), x=0)이다.
//     Java 문법에는 그 밖의 꼴이 없다. this(...), super(...) 도 자리이고 이름은 this, super 다.
//  2. NewClassTree 하나가 한 자리다(new T(...)). 이름은 타입의 마지막 이름이다.
//     타입을 이름 하나로 적었으면 x=1, a.b.T 로 적었거나 바깥 객체를 거쳤으면(outer.new T()) x=0 이다.
//     enum 상수(RED("r"))는 new 를 적지 않은 것이라 자리가 아니다. 배열(new T[n])도 자리가 아니다.
//  3. 열쇠는 파일, 그 이름이 적힌 줄, 그 이름, x 다. 식이 시작한 줄이 아니다.
//     열쇠가 같은 호출이 한 줄에 여럿이면 한 줄로 합치고 선언을 모두 적는다. 그 가운데 하나라도 답이 없으면 합친 줄도 답이 없다.
//  4. 선언은 javac 가 오버로드까지 가려 고른 메서드다. 물려받은 메서드는 그것을 적은 조상(클래스, 인터페이스)의 것이다.
//     인터페이스를 거친 호출은 인터페이스에 적힌 메서드를 적는다. 구현한 메서드로 따라가지 않는다.
//     함수형 인터페이스 타입의 변수나 필드를 부른 호출(f.apply(x))에도 javac 는 그 인터페이스의 메서드를 준다. 변수나 필드를 적지 않는다.
//  5. new T(...), this(...), super(...) 는 고른 생성자가 소스에 적혀 있으면 그 생성자를 적는다(이름은 클래스 이름, 종류 Constructor).
//     적히지 않은 생성자면(기본 생성자, record 의 머리) 그 타입을 적는다(Class, Interface, Enum, Record, Annotation).
//     이름 없는 클래스(new T(...) { })는 T 의 생성자를, T 가 인터페이스면 T 를 적는다.
//  6. record 의 머리에만 적힌 접근자(p.x())는 그 구성 요소를 적는다(RecordComponent, 정의가 아니다).
//     enum 의 values(), valueOf() 처럼 소스에 적힌 자리가 없는 멤버는 선언 없이 r=true, o=false 다.
//  7. JDK 와 jar 의 선언은 저장소 밖이다(r=true, o=true, 선언 없음).
//  8. 자리가 아닌 것: 메서드 참조(T::f, T::new), 어노테이션. 람다 몸통과 이름 없는 클래스 안의 호출은 자리다.
//  9. 답이 없는 자리는 r=false 이고 선언이 없다. 채점기는 이 자리의 확정을 옳고 그름을 가릴 수 없는 것으로 센다(docs/decisions.md D26).
//     javac 가 답을 냈어도 모르는 타입 때문에 그 답이 달라질 수 있으면 답이 없는 것으로 친다.
//     - javac 가 이름을 풀지 못했다.
//     - 이름과 받을 수 있는 인자 수가 같은 후보가 둘 이상인데, 타입을 믿을 수 없는 인자가 있거나 후보 가운데 타입을 모르는 매개변수가 있다.
//       javac 는 모르는 타입을 무엇과도 맞는 것으로 보고 후보 하나를 오류 없이 고른다.
//       후보는 물려받은 것까지 세고, 저장소의 클래스는 적힌 선언에서 읽는다. javac 가 타입을 모르는 매개변수의 오버로드를 같은 메서드로 보고 버리기 때문이다.
//       타입을 믿을 수 없는 식은 타입을 모르는 식, 조상을 모르는 클래스의 식, 답이 없는 호출이 돌려준 값이다.
//       필드나 배열 요소를 거친 식(a.b, a[0])은 앞의 식을, 타입을 적지 않은 변수(var, 람다 매개변수, 반복 변수)는 값을 준 식이나 람다를 받은 호출을 따라간다.
//     - 받는 쪽(a.f() 의 a)의 타입을 믿을 수 없다.
//     - 메서드를 찾은 클래스의 조상 가운데 javac 가 찾지 못한 타입이 있다. 그 조상이 더 맞는 오버로드를 가질 수 있다.
//       이름만으로 부른 호출은 그 메서드를 가진 클래스에 이를 때까지 거친 바깥 클래스들도 본다.
//     - static import 로 들어온 메서드인데 같은 이름을 들여올 수 있는 static import 를 javac 가 찾지 못했다.
//     - 그 파일에 javac 가 찾지 못한 import a.b.C 가 있는데 C 라는 이름이 다른 클래스로 이어졌다. javac 는 이때 같은 패키지의 C 를 오류 없이 고른다.
//       ponytail: 그런 파일은 자리 전부를 답이 없는 것으로 친다. 아까우면 C 를 거친 자리만 가린다.
//     - 선언이 든 클래스가 저장소에 여럿이고 호출한 파일의 소스 뿌리에 그것이 하나만 있지 않다.
//     - javac 가 저장소 밖(JDK, jar)에서 찾은 클래스를 저장소도 적고 있다(JDK 를 흉내 낸 파일, 읽지 않은 파일).
//
// 정의인가(d[4]): 메서드, 생성자, 타입이 정의다. record 의 구성 요소는 아니다.
// 선언의 첫 줄은 어노테이션과 꾸밈말(public, static)이 시작한 줄이고 문서 주석은 넣지 않는다. 끝 줄은 닫는 중괄호나 세미콜론의 줄이다.
//
// javac 가 읽는 파일. 빌드 도구를 돌리지 않으므로 저장소의 .java 파일을 한 번에 모두 준다. 점으로 시작하는 폴더의 파일도 준다.
//   - 소스 뿌리는 파일마다 package 선언으로 찾는다: package x.y 인 …/x/y/Z.java 의 뿌리는 … 이다. package 선언이 없으면 그 폴더가 뿌리다.
//     폴더가 package 와 맞지 않는 파일은 읽지 않는다(package does not match path). 시험 자료나 틀 파일이 그렇다.
//   - module-info.java 는 읽지 않는다. 하나라도 주면 javac 가 모든 파일을 그 모듈로 보고, 모듈이 내보이지 않은 JDK 패키지를 못 찾는다.
//   - package-info.java 는 다른 파일처럼 읽는다. import 만 낸다.
//   - 시험 코드(src/test)와 저장소에 넣어 둔 생성 코드도 다른 파일처럼 읽는다. main 과 test 를 가르지 않는다.
//   - 문법 오류가 있는 파일(JDK 21 뒤의 문법 포함)은 읽지 않는다(syntax error).
//   - 맨 바깥 타입의 이름이 같은 파일이 여럿이면 경로 순으로 첫 파일만 읽는다(duplicate class).
//     ponytail: 뿌리마다 제 사본을 먼저 보게 하지 않는다. 같은 클래스를 두 벌 가진 저장소(guava 의 android)는 절반을 읽지 못한다. 필요하면 뿌리별로 javac 를 따로 돌린다.
//   - JDK 모듈의 패키지를 적은 파일은 javac 가 받지 않는다(jdk package).
//   - 읽은 파일은 javac 작업 하나로 타입 검사한다. 나눠 돌리지 않는다. 가장 큰 시험 저장소(3,683 파일)가 메모리 1GB 안에서 끝난다(힙 한도 1,100MB).
// 클래스 경로(: 로 이은 jar 와 폴더)를 주면 javac 가 거기서 라이브러리의 클래스를 읽는다. 자료로만 읽는다(-proc:none 이라 jar 의 어노테이션 처리기도 돌지 않는다).
// 저장소의 코드는 읽기만 한다. 클래스 파일은 만들지 않는다(JavacTask.analyze 까지만 한다).
//
// 모르는 타입이 javac 의 답을 바꾸는 길 가운데 막지 못한 것이 있을 수 있다. jar 없이 낸 정답과 jar 를 주고 낸 정답을 맞춰 보면 드러난다.
import com.sun.source.tree.AnnotatedTypeTree;
import com.sun.source.tree.ArrayAccessTree;
import com.sun.source.tree.ArrayTypeTree;
import com.sun.source.tree.ClassTree;
import com.sun.source.tree.CompilationUnitTree;
import com.sun.source.tree.EnhancedForLoopTree;
import com.sun.source.tree.ExpressionStatementTree;
import com.sun.source.tree.ExpressionTree;
import com.sun.source.tree.IdentifierTree;
import com.sun.source.tree.ImportTree;
import com.sun.source.tree.LambdaExpressionTree;
import com.sun.source.tree.MemberSelectTree;
import com.sun.source.tree.MethodInvocationTree;
import com.sun.source.tree.MethodTree;
import com.sun.source.tree.NewClassTree;
import com.sun.source.tree.ParameterizedTypeTree;
import com.sun.source.tree.ParenthesizedTree;
import com.sun.source.tree.Tree;
import com.sun.source.tree.TypeCastTree;
import com.sun.source.tree.VariableTree;
import com.sun.source.util.JavacTask;
import com.sun.source.util.SourcePositions;
import com.sun.source.util.TaskEvent;
import com.sun.source.util.TaskListener;
import com.sun.source.util.TreePath;
import com.sun.source.util.TreePathScanner;
import com.sun.source.util.Trees;
import java.io.IOException;
import java.io.PrintStream;
import java.io.Writer;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import java.util.Set;
import java.util.TreeMap;
import java.util.TreeSet;
import java.util.stream.Stream;
import javax.lang.model.SourceVersion;
import javax.lang.model.element.Element;
import javax.lang.model.element.ElementKind;
import javax.lang.model.element.ExecutableElement;
import javax.lang.model.element.PackageElement;
import javax.lang.model.element.TypeElement;
import javax.lang.model.element.VariableElement;
import javax.lang.model.type.ArrayType;
import javax.lang.model.type.DeclaredType;
import javax.lang.model.type.TypeKind;
import javax.lang.model.type.TypeMirror;
import javax.lang.model.util.ElementFilter;
import javax.lang.model.util.Elements;
import javax.lang.model.util.Types;
import javax.tools.Diagnostic;
import javax.tools.DiagnosticListener;
import javax.tools.JavaCompiler;
import javax.tools.JavaFileObject;
import javax.tools.StandardJavaFileManager;
import javax.tools.StandardLocation;
import javax.tools.ToolProvider;

public final class Truth {
    // [파일, 이름, 줄, 종류, 정의인가, 선언의 첫 줄, 끝 줄]
    record Decl(String file, String name, int line, String kind, boolean defines, int first, int last) {}

    // 호출 식 하나의 답.
    sealed interface Answer {}

    record Declared(Decl decl) implements Answer {}

    // 저장소 밖의 선언, 소스에 적힌 자리가 없는 멤버.
    enum Elsewhere implements Answer { OUTSIDE, UNWRITTEN }

    // 답이 없다: 까닭과, 몰랐던 타입을 들여온 패키지(따라가지 못했으면 null).
    record None(String why, String lost) implements Answer {}

    record Key(String file, int line, String name, int lexical) {}

    record Link(String project, String file, String spec, String target, boolean resolved) {}

    // 호출 식 하나와, 이름만으로 불렀는지.
    record Call(TreePath path, boolean lexical) {}

    // 오버로드 후보 하나: 매개변수 수, 마지막 매개변수가 배열인지(가변 인자일 수 있다), 타입을 모르는 매개변수가 있으면 그것을 들여온 패키지("" 는 따라가지 못함).
    record Candidate(int parameters, boolean spread, String lost) {}

    // 디스크의 .java 파일 하나.
    static final class Source {
        final Path path;
        final String file;
        String project;
        String packageName = "";
        List<String> types = List.of();
        String why = "";

        Source(Path path, String file) {
            this.path = path;
            this.file = file;
        }

        String folder() {
            int slash = file.lastIndexOf('/');
            return slash < 0 ? "." : file.substring(0, slash);
        }
    }

    // javac 가 읽은 파일 하나와, 줄 번호와 import 를 찾을 때 쓰는 것.
    final class Unit {
        final CompilationUnitTree tree;
        final Source source;
        final CharSequence text;
        final int[] breaks;
        final Set<String> statics = new HashSet<>();     // 이름을 적어 들여온 static 멤버
        final Set<String> lostStatics = new HashSet<>(); // 그 가운데 javac 가 타입을 찾지 못한 것
        final List<String> lostStars = new ArrayList<>(); // 찾지 못한 import a.b.*, import static a.B.* 의 앞 이름
        final List<String> lostStaticStars = new ArrayList<>(); // 그 가운데 static 인 것. 메서드는 여기서만 들어온다
        final Map<String, String> lostNames = new HashMap<>(); // 찾지 못한 import a.b.C, import static a.B.m 의 끝 이름 → 앞 이름
        String shadowed; // 그 끝 이름을 javac 가 다른 클래스로 이었으면 그 import 의 앞 이름
        final Set<TypeElement> staticFrom = new LinkedHashSet<>(); // javac 가 찾은 static import 의 타입

        Unit(CompilationUnitTree tree, Source source) throws IOException {
            this.tree = tree;
            this.source = source;
            text = tree.getSourceFile().getCharContent(true);
            breaks = breaksOf(text);
        }

        int line(long offset) {
            int at = Arrays.binarySearch(breaks, (int) offset);
            return (at < 0 ? -at - 1 : at) + 1;
        }
    }

    static int[] breaksOf(CharSequence text) {
        int[] found = new int[text.length()];
        int count = 0;
        for (int at = 0; at < text.length(); at++) {
            if (text.charAt(at) == '\n') found[count++] = at;
        }
        return Arrays.copyOf(found, count);
    }

    static final List<String> OPTIONS = List.of("-proc:none", "-nowarn", "-Xmaxerrs", String.valueOf(Integer.MAX_VALUE));
    static final Set<ElementKind> TYPES = Set.of(ElementKind.CLASS, ElementKind.INTERFACE, ElementKind.ENUM, ElementKind.RECORD, ElementKind.ANNOTATION_TYPE);
    static final Map<ElementKind, String> KINDS = Map.of(ElementKind.CLASS, "Class", ElementKind.INTERFACE, "Interface",
        ElementKind.ENUM, "Enum", ElementKind.RECORD, "Record", ElementKind.ANNOTATION_TYPE, "Annotation");

    final Path root;
    final List<Source> sources = new ArrayList<>();
    final Map<URI, Source> byUri = new HashMap<>();
    final Map<String, Source> byFile = new HashMap<>();
    final Set<String> repoTypes = new HashSet<>();                    // 저장소의 파일이 적은 맨 바깥 타입(읽지 않은 파일의 것도)
    final Map<String, Set<String>> packageFolders = new HashMap<>();  // 패키지 → 읽은 파일이 있는 폴더
    final Map<String, List<String>> rivals = new HashMap<>();         // 같은 클래스를 적은 파일이 또 있는 파일 → 그 파일들의 소스 뿌리
    final Map<CompilationUnitTree, Unit> units = new LinkedHashMap<>();
    final Map<Element, Answer> declared = new HashMap<>();
    final Map<Tree, Answer> answers = new HashMap<>();
    final Map<TypeElement, Map<String, List<Candidate>>> candidates = new HashMap<>();
    final List<TreePath> untyped = new ArrayList<>(); // 타입을 적지 않은 변수의 선언
    final Map<Element, TreePath> inferred = new HashMap<>();
    final Map<TypeElement, Optional<String>> ancestors = new HashMap<>();
    final Map<Key, List<Answer>> sites = new HashMap<>();
    final Set<Link> links = new TreeSet<>(Comparator.comparing(Link::file).thenComparing(Link::spec)
        .thenComparing(Link::target, Comparator.nullsFirst(Comparator.naturalOrder())));
    final Set<URI> refused = new HashSet<>();
    final Map<Element, String> stopped = new LinkedHashMap<>(); // javac 가 검사하다 멈춘 클래스 → 멈춘 자리
    Element analyzing;
    int errors;
    int expressions;
    Trees trees;
    Types types;
    Elements elements;
    SourcePositions positions;

    Truth(Path root) {
        this.root = root;
    }

    String rel(Path path) {
        String found = root.relativize(path).toString().replace('\\', '/');
        return found.isEmpty() ? "." : found;
    }

    void walk() throws IOException {
        // 점으로 시작하는 폴더도 본다. 링크된 파일은 가리킨 것을 보고, 링크된 폴더에는 들어가지 않는다.
        try (Stream<Path> found = Files.walk(root)) {
            found.filter(file -> file.getFileName().toString().endsWith(".java") && Files.isRegularFile(file)).forEach(file -> {
                Source source = new Source(file, rel(file));
                sources.add(source);
                byUri.put(file.toUri(), source);
                byFile.put(source.file, source);
            });
        }
        sources.sort(Comparator.comparing(source -> source.file));
    }

    List<JavaFileObject> objects(StandardJavaFileManager files, List<Source> given) {
        List<JavaFileObject> found = new ArrayList<>();
        files.getJavaFileObjectsFromPaths(given.stream().map(source -> source.path).toList()).forEach(found::add);
        return found;
    }

    // 파일마다 package 와 맨 바깥 타입을 읽어 소스 뿌리와 읽지 않을 까닭을 정한다. 타입 검사는 하지 않는다.
    void scan(JavaCompiler javac, StandardJavaFileManager files) throws IOException {
        Set<URI> broken = new HashSet<>();
        DiagnosticListener<JavaFileObject> listener = found -> {
            if (found.getKind() == Diagnostic.Kind.ERROR && found.getSource() != null) broken.add(found.getSource().toUri());
        };
        List<Source> parsed = sources.stream().filter(source -> !source.path.endsWith("module-info.java")).toList();
        JavacTask task = (JavacTask) javac.getTask(null, files, listener, OPTIONS, null, objects(files, parsed));
        for (CompilationUnitTree unit : task.parse()) {
            Source source = byUri.get(unit.getSourceFile().toUri());
            source.packageName = unit.getPackageName() == null ? "" : unit.getPackageName().toString();
            source.types = unit.getTypeDecls().stream().filter(ClassTree.class::isInstance)
                .map(type -> ((ClassTree) type).getSimpleName().toString()).toList();
        }
        Map<String, Source> owners = new HashMap<>();
        for (Source source : sources) {
            String folder = source.folder();
            String tail = source.packageName.replace('.', '/');
            if (tail.isEmpty()) source.project = folder;
            else if (folder.equals(tail)) source.project = ".";
            else if (folder.endsWith("/" + tail)) source.project = folder.substring(0, folder.length() - tail.length() - 1);
            List<String> named = source.types.stream().map(type -> source.packageName.isEmpty() ? type : source.packageName + "." + type).toList();
            repoTypes.addAll(named);
            if (source.path.endsWith("module-info.java")) source.why = "module-info";
            else if (broken.contains(source.path.toUri())) source.why = "syntax error";
            else if (source.project == null) source.why = "package does not match path";
            else {
                Source first = named.stream().map(owners::get).filter(owner -> owner != null).findFirst().orElse(null);
                if (first != null) {
                    source.why = "duplicate class";
                    rivals.computeIfAbsent(first.file, file -> new ArrayList<>(List.of(first.project))).add(source.project);
                } else {
                    named.forEach(type -> owners.put(type, source));
                    packageFolders.computeIfAbsent(source.packageName, name -> new TreeSet<>()).add(folder);
                }
            }
        }
    }

    // 읽을 파일을 javac 작업 하나로 타입 검사하고 파일마다 import 와 호출하는 곳을 적는다.
    void attribute(JavaCompiler javac, StandardJavaFileManager files) throws IOException {
        DiagnosticListener<JavaFileObject> listener = found -> {
            if (found.getKind() != Diagnostic.Kind.ERROR) return;
            errors++;
            if ("compiler.err.package.in.other.module".equals(found.getCode()) && found.getSource() != null) refused.add(found.getSource().toUri());
        };
        List<Source> read = sources.stream().filter(source -> source.why.isEmpty()).toList();
        JavacTask task = (JavacTask) javac.getTask(null, files, listener, OPTIONS, null, objects(files, read));
        trees = Trees.instance(task);
        types = task.getTypes();
        elements = task.getElements();
        positions = trees.getSourcePositions();
        task.addTaskListener(new TaskListener() {
            @Override
            public void started(TaskEvent event) {
                if (event.getKind() == TaskEvent.Kind.ANALYZE) analyzing = event.getTypeElement();
            }
        });
        // 호출 식은 타입 검사 전에 모은다. javac 가 검사하며 끼워 넣는 것(기본 생성자의 super())을 세지 않고,
        // 검사하며 고쳐 쓰는 것(outer.new T() { } 의 outer)을 고치기 전의 꼴로 읽으려는 것이다.
        Map<Unit, List<Call>> calls = new LinkedHashMap<>();
        for (CompilationUnitTree tree : task.parse()) {
            Unit unit = new Unit(tree, byUri.get(tree.getSourceFile().toUri()));
            units.put(tree, unit);
            List<Call> found = new ArrayList<>();
            new TreePathScanner<Void, Void>() {
                @Override
                public Void visitMethodInvocation(MethodInvocationTree call, Void none) {
                    found.add(new Call(getCurrentPath(), call.getMethodSelect() instanceof IdentifierTree));
                    return super.visitMethodInvocation(call, none);
                }

                @Override
                public Void visitNewClass(NewClassTree created, Void none) {
                    found.add(new Call(getCurrentPath(), bare(created.getIdentifier()) instanceof IdentifierTree && created.getEnclosingExpression() == null));
                    return super.visitNewClass(created, none);
                }

                // 타입을 적지 않은 변수(var, 람다 매개변수)는 검사 전에만 가려낼 수 있다. 검사하면 javac 가 타입을 채워 넣는다.
                @Override
                public Void visitVariable(VariableTree variable, Void none) {
                    if (variable.getType() == null) untyped.add(getCurrentPath());
                    return super.visitVariable(variable, none);
                }
            }.scan(tree, null);
            calls.put(unit, found);
        }
        // javac 21 은 오류가 있는 코드에서 멈추기도 한다(AssertionError). 멈춘 클래스를 건너뛰고 남은 클래스를 이어서 검사한다.
        for (int left = read.size(); ; left--) {
            try {
                task.analyze();
                break;
            } catch (RuntimeException | AssertionError | StackOverflowError failure) {
                if (left == 0) throw failure;
                Throwable cause = failure.getCause() == null ? failure : failure.getCause();
                if (cause instanceof OutOfMemoryError memory) throw memory;
                String where = Arrays.stream(cause.getStackTrace()).map(StackTraceElement::toString)
                    .filter(frame -> frame.contains(".javac.comp.")).findFirst().orElse("");
                stopped.put(analyzing, cause.getClass().getSimpleName() + " " + where);
            }
        }
        for (TreePath variable : untyped) {
            if (element(variable) instanceof VariableElement found) inferred.put(found, variable);
        }
        calls.keySet().removeIf(unit -> {
            if (refused.contains(unit.source.path.toUri())) unit.source.why = "jdk package";
            return !unit.source.why.isEmpty();
        });
        for (Unit unit : calls.keySet()) {
            for (ImportTree imported : unit.tree.getImports()) imports(unit, imported);
            if (unit.lostNames.isEmpty()) continue;
            // 찾지 못한 import 의 이름을 javac 는 같은 패키지나 import a.b.* 의 같은 이름 클래스로 잇는다. 그런 파일의 답은 믿을 수 없다.
            new TreePathScanner<Void, Void>() {
                @Override
                public Void visitIdentifier(IdentifierTree named, Void none) {
                    String from = unit.lostNames.get(named.getName().toString());
                    if (from != null && element(getCurrentPath()) instanceof TypeElement type && known(type)) unit.shadowed = from;
                    return null;
                }
            }.scan(unit.tree, null);
        }
        calls.forEach((unit, found) -> found.forEach(call -> site(unit, call.path(), call.lexical())));
    }

    Element element(TreePath path) {
        try {
            return trees.getElement(path);
        } catch (RuntimeException | AssertionError failure) {
            return null;
        }
    }

    TypeMirror type(TreePath path) {
        try {
            return trees.getTypeMirror(path);
        } catch (RuntimeException | AssertionError failure) {
            return null;
        }
    }

    static boolean known(Element found) {
        return found != null && found.asType() != null && found.asType().getKind() != TypeKind.ERROR;
    }

    TypeElement outermost(Element found) {
        Element at = found;
        while (at != null && !(at.getEnclosingElement() instanceof PackageElement)) at = at.getEnclosingElement();
        return at instanceof TypeElement type ? type : null;
    }

    // import 하나: 적힌 이름이 가리키는 타입의 파일이나 패키지의 폴더.
    void imports(Unit unit, ImportTree imported) {
        MemberSelectTree name = (MemberSelectTree) imported.getQualifiedIdentifier();
        boolean star = name.getIdentifier().contentEquals("*");
        TreePath whole = new TreePath(new TreePath(new TreePath(unit.tree), imported), name);
        Element found = element(star || imported.isStatic() ? new TreePath(whole, name.getExpression()) : whole);
        String spec = (imported.isStatic() ? "static " : "") + name;
        List<String> targets = new ArrayList<>();
        // seen 은 javac 가 찾았는지, resolved 는 찾은 것을 답으로 믿을 수 있는지다(judge).
        boolean seen = false;
        boolean resolved = false;
        if (found instanceof PackageElement named) {
            seen = resolved = elements.getPackageElement(named.getQualifiedName()) != null;
            targets.addAll(packageFolders.getOrDefault(named.getQualifiedName().toString(), Set.of()));
        } else if (found instanceof TypeElement type && known(type)) {
            Answer answer = judge(unit, type);
            seen = true;
            resolved = !(answer instanceof None);
            if (imported.isStatic()) unit.staticFrom.add(type);
            if (answer instanceof Declared written) targets.add(written.decl().file());
        }
        if (!seen && star) unit.lostStars.add(name.getExpression().toString());
        if (!seen && star && imported.isStatic()) unit.lostStaticStars.add(name.getExpression().toString());
        if (!seen && !star) unit.lostNames.put(name.getIdentifier().toString(), name.getExpression().toString());
        if (imported.isStatic() && !star) (seen ? unit.statics : unit.lostStatics).add(name.getIdentifier().toString());
        if (targets.isEmpty()) targets.add(null);
        for (String target : targets) links.add(new Link(unit.source.project, unit.source.file, spec, target, resolved));
    }

    // 호출 식 하나를 열쇠와 답으로 적는다.
    void site(Unit unit, TreePath path, boolean lexical) {
        Tree name;
        Answer answer;
        if (path.getLeaf() instanceof NewClassTree created) {
            // enum 상수는 파서가 new 식으로 바꿔 둔 것이다.
            if (path.getParentPath().getLeaf() instanceof VariableTree holder && holder.getInitializer() == created) {
                Element constant = element(path.getParentPath());
                if (constant != null && constant.getKind() == ElementKind.ENUM_CONSTANT) return;
            }
            name = bare(created.getIdentifier());
        } else {
            name = ((MethodInvocationTree) path.getLeaf()).getMethodSelect();
        }
        answer = answer(unit, path);
        if (unit.shadowed != null) answer = new None("찾지 못한 import 의 이름이 다른 클래스로 이어짐", unit.shadowed);
        expressions++;
        String text = name instanceof MemberSelectTree select ? select.getIdentifier().toString() : ((IdentifierTree) name).getName().toString();
        // 선택 식은 마지막 이름에서 끝난다. 이름 하나는 그 자리에서 시작한다.
        long at = name instanceof MemberSelectTree ? positions.getEndPosition(unit.tree, name) - text.length() : positions.getStartPosition(unit.tree, name);
        sites.computeIfAbsent(new Key(unit.source.file, unit.line(at), text, lexical ? 1 : 0), key -> new ArrayList<>()).add(answer);
    }

    // 호출 식 하나의 답. 받는 쪽이나 인자가 호출이면 그 답을 다시 묻게 되므로 적어 둔다.
    Answer answer(Unit unit, TreePath path) {
        Answer seen = answers.get(path.getLeaf());
        if (seen != null) return seen;
        Answer answer = path.getLeaf() instanceof NewClassTree created ? answerNew(unit, path, created)
            : answerCall(unit, path, (MethodInvocationTree) path.getLeaf());
        answers.put(path.getLeaf(), answer);
        return answer;
    }

    // 타입 인자, 어노테이션을 벗긴 타입 이름.
    static Tree bare(Tree type) {
        while (true) {
            if (type instanceof ParameterizedTypeTree applied) type = applied.getType();
            else if (type instanceof AnnotatedTypeTree annotated) type = annotated.getUnderlyingType();
            else if (type instanceof ArrayTypeTree array) type = array.getType();
            else return type;
        }
    }

    TreePath barePath(TreePath type) {
        while (true) {
            Tree leaf = type.getLeaf();
            if (leaf instanceof ParameterizedTypeTree applied) type = new TreePath(type, applied.getType());
            else if (leaf instanceof AnnotatedTypeTree annotated) type = new TreePath(type, annotated.getUnderlyingType());
            else if (leaf instanceof ArrayTypeTree array) type = new TreePath(type, array.getType());
            else return type;
        }
    }

    Answer answerNew(Unit unit, TreePath path, NewClassTree created) {
        TreePath named = barePath(new TreePath(path, created.getIdentifier()));
        Element found = element(path);
        if (created.getClassBody() != null) {
            // 이름 없는 클래스의 생성자는 javac 가 지어 넣은 것이다. 그 첫 문장 super(...) 가 T 의 생성자를 부른다.
            found = null;
            TreePath body = new TreePath(path, created.getClassBody());
            for (Tree member : created.getClassBody().getMembers()) {
                if (member instanceof MethodTree built && built.getName().contentEquals("<init>") && built.getBody() != null
                    && !built.getBody().getStatements().isEmpty()
                    && built.getBody().getStatements().get(0) instanceof ExpressionStatementTree first
                    && first.getExpression() instanceof MethodInvocationTree up) {
                    TreePath inside = new TreePath(new TreePath(new TreePath(body, built), built.getBody()), first);
                    found = element(new TreePath(inside, up));
                }
            }
            Element type = element(named);
            if (!(type instanceof TypeElement) || !known(type)) return unsolved(unit, path);
            if (!(found instanceof ExecutableElement) || found.getEnclosingElement() != type) return judge(unit, type);
        }
        if (!(found instanceof ExecutableElement chosen)) return unsolved(unit, path);
        return created(unit, path, chosen, created.getArguments());
    }

    // new T(...), this(...), super(...) 가 고른 생성자.
    Answer created(Unit unit, TreePath path, ExecutableElement chosen, List<? extends ExpressionTree> arguments) {
        TypeElement owner = (TypeElement) chosen.getEnclosingElement();
        String lost = vague(unit, path, arguments, candidates(owner).getOrDefault("<init>", List.of()));
        return lost != null ? new None("오버로드를 가릴 수 없음", lost) : judge(unit, chosen);
    }

    // javac 가 풀지 못한 호출. 검사하다 멈춘 클래스 안이면 그렇게 적는다.
    None unsolved(Unit unit, TreePath path) {
        for (TreePath at = path; at != null; at = at.getParentPath()) {
            if (at.getLeaf() instanceof ClassTree && stopped.containsKey(element(at))) return new None("javac 가 멈춘 클래스 안", null);
        }
        return new None("javac 가 풀지 못함", blame(unit, path, 0));
    }

    Answer answerCall(Unit unit, TreePath path, MethodInvocationTree call) {
        if (!(element(path) instanceof ExecutableElement chosen)) return unsolved(unit, path);
        if (chosen.getKind() == ElementKind.CONSTRUCTOR) return created(unit, path, chosen, call.getArguments());
        TypeElement owner = (TypeElement) chosen.getEnclosingElement();
        String name = chosen.getSimpleName().toString();
        TypeElement searched = null;
        if (call.getMethodSelect() instanceof MemberSelectTree select) {
            TreePath target = new TreePath(new TreePath(path, select), select.getExpression());
            String lost = doubt(unit, target);
            if (lost != null) return new None("받는 쪽의 타입을 믿을 수 없음", lost);
            searched = classOf(type(target));
        } else {
            None lost = reach(unit, path, owner, name);
            if (lost != null) return lost;
            searched = holder(path, owner);
        }
        // static import 로 들어온 이름은 그 파일이 static import 한 타입 모두가 후보를 낸다.
        Set<TypeElement> from = new LinkedHashSet<>(searched == null && call.getMethodSelect() instanceof IdentifierTree ? unit.staticFrom : List.of());
        from.add(searched == null ? owner : searched);
        List<Candidate> named = new ArrayList<>();
        for (TypeElement type : from) {
            if (ancestor(type) != null) return new None("조상 타입을 모름", ancestor(type));
            named.addAll(candidates(type).getOrDefault(name, List.of()));
        }
        String lost = vague(unit, path, call.getArguments(), named);
        return lost != null ? new None("오버로드를 가릴 수 없음", lost) : judge(unit, chosen);
    }

    // 이름 하나로 적은 멤버(메서드, 필드)를 가진 클래스: 안쪽 클래스부터 그 멤버를 물려받았거나 적은 첫 클래스다. 없으면 static import 로 들어온 것이다.
    TypeElement holder(TreePath path, TypeElement owner) {
        for (TreePath at = path; at != null; at = at.getParentPath()) {
            if (at.getLeaf() instanceof ClassTree && element(at) instanceof TypeElement enclosing
                && types.isSubtype(types.erasure(enclosing.asType()), types.erasure(owner.asType()))) return enclosing;
        }
        return null;
    }

    // 이름 하나로 적은 멤버를 javac 가 찾은 길을 믿을 수 없으면 그 까닭을 낸다. 믿을 수 있으면 null 이다.
    // 그 멤버를 가진 클래스에 이르기까지 거친 클래스 가운데 조상을 모르는 것이 있으면 그 조상이 같은 이름의 멤버를 가질 수 있다.
    // static import 로 들어왔는데 같은 이름을 들여올 수 있는 static import 를 찾지 못했어도 그렇다.
    None reach(Unit unit, TreePath path, TypeElement owner, String name) {
        TypeElement holder = holder(path, owner);
        for (TreePath at = path; at != null; at = at.getParentPath()) {
            if (!(at.getLeaf() instanceof ClassTree) || !(element(at) instanceof TypeElement enclosing)) continue;
            if (ancestor(enclosing) != null) return new None("조상 타입을 모름", ancestor(enclosing));
            if (enclosing == holder) return null;
        }
        if (unit.lostStatics.contains(name)) return new None("static import 를 모름", imported(unit, name));
        boolean certain = unit.lostStaticStars.isEmpty() || unit.statics.contains(name);
        return certain ? null : new None("static import 를 모름", String.join("|", unit.lostStaticStars));
    }

    // 이름과 인자 수가 맞는 후보가 둘 이상일 때, 타입을 믿을 수 없는 인자나 타입을 모르는 매개변수가 있으면 javac 의 선택을 믿을 수 없다.
    // javac 는 모르는 타입을 무엇과도 맞는 것으로 본다. 그때 몰랐던 타입을 들여온 패키지("" 는 따라가지 못함)를 내고, 믿을 수 있으면 null 을 낸다.
    String vague(Unit unit, TreePath path, List<? extends ExpressionTree> arguments, List<Candidate> candidates) {
        List<Candidate> fitting = candidates.stream()
            .filter(candidate -> candidate.spread() ? arguments.size() >= candidate.parameters() - 1 : arguments.size() == candidate.parameters()).toList();
        if (fitting.size() < 2) return null;
        for (ExpressionTree argument : arguments) {
            String lost = doubt(unit, new TreePath(path, argument));
            if (lost != null) return lost;
        }
        return fitting.stream().map(Candidate::lost).filter(lost -> lost != null).findFirst().orElse(null);
    }

    // 타입이 가진 메서드와 생성자(<init>)를 이름별로 낸다. 물려받은 메서드까지 넣고, 매개변수를 적은 글자가 같은 것은 가장 아래 클래스의 것만 둔다.
    // 소스의 클래스는 Element 가 아니라 적힌 선언(MethodTree)에서 읽는다. javac 는 타입을 모르는 매개변수를 가진 메서드와
    // 인자 수가 같은 다른 오버로드를 같은 메서드로 보고 하나를 버린다(Element 에도 getAllMembers 에도 나오지 않는다).
    Map<String, List<Candidate>> candidates(TypeElement type) {
        Map<String, List<Candidate>> seen = candidates.get(type);
        if (seen != null) return seen;
        Map<String, List<Candidate>> found = new HashMap<>();
        candidates.put(type, found);
        Set<String> written = new HashSet<>();
        TreePath declared = trees.getPath(type);
        if (declared != null && declared.getLeaf() instanceof ClassTree body) {
            Unit unit = units.get(declared.getCompilationUnit());
            for (Tree member : body.getMembers()) {
                if (!(member instanceof MethodTree method)) continue;
                List<? extends VariableTree> parameters = method.getParameters();
                String lost = null;
                for (VariableTree parameter : parameters) {
                    TreePath at = new TreePath(new TreePath(new TreePath(declared, method), parameter), parameter.getType());
                    if (lost == null && unknown(type(at))) lost = lostType(unit, at) == null ? "" : lostType(unit, at);
                }
                boolean spread = !parameters.isEmpty() && parameters.get(parameters.size() - 1).getType() instanceof ArrayTypeTree;
                String signature = method.getName() + parameters.stream().map(parameter -> String.valueOf(parameter.getType())).toList().toString();
                if (written.add(signature)) found.computeIfAbsent(method.getName().toString(), name -> new ArrayList<>()).add(new Candidate(parameters.size(), spread, lost));
            }
        } else {
            for (Element member : type.getEnclosedElements()) {
                if (!(member instanceof ExecutableElement method)) continue;
                String signature = method.getSimpleName() + method.getParameters().stream().map(parameter -> parameter.asType().toString()).toList().toString();
                boolean lost = method.getParameters().stream().anyMatch(parameter -> unknown(parameter.asType()));
                if (written.add(signature)) {
                    found.computeIfAbsent(method.getSimpleName().toString(), name -> new ArrayList<>())
                        .add(new Candidate(method.getParameters().size(), method.isVarArgs(), lost ? "" : null));
                }
            }
        }
        for (TypeMirror up : types.directSupertypes(type.asType())) {
            if (!(types.asElement(up) instanceof TypeElement above)) continue;
            candidates(above).forEach((name, inherited) -> {
                if (!name.equals("<init>")) found.computeIfAbsent(name, key -> new ArrayList<>()).addAll(inherited);
            });
        }
        return found;
    }

    // 식의 타입이 라이브러리를 알면 달라질 수 있으면 그 까닭이 된 패키지("" 는 따라가지 못함)를, 믿을 수 있으면 null 을 낸다.
    String doubt(Unit unit, TreePath path) {
        if (path.getLeaf() instanceof ParenthesizedTree wrapped) return doubt(unit, new TreePath(path, wrapped.getExpression()));
        TypeMirror found = type(path);
        if (unknown(found)) {
            String lost = blame(unit, path, 0);
            return lost == null ? "" : lost;
        }
        if (classOf(found) != null && ancestor(classOf(found)) != null) return ancestor(classOf(found));
        // 이름 하나로 적은 필드도 메서드처럼 조상이나 static import 를 몰라 다른 것으로 이어졌을 수 있다.
        if (path.getLeaf() instanceof IdentifierTree named && element(path) instanceof VariableElement field && field.getKind().isField()
            && field.getEnclosingElement() instanceof TypeElement owner && reach(unit, path, owner, named.getName().toString()) instanceof None lost) {
            return lost.lost() == null ? "" : lost.lost();
        }
        // 고른 메서드를 믿을 수 없으면 그것이 돌려주는 타입도 믿을 수 없다.
        if (path.getLeaf() instanceof MethodInvocationTree && answer(unit, path) instanceof None none) return none.lost() == null ? "" : none.lost();
        // 필드나 배열 요소를 거친 식(a.b, a[0])은 그 앞의 식을 믿을 수 있어야 한다. 타입이나 패키지 이름을 거친 것(T.b)은 식이 아니다.
        if (path.getLeaf() instanceof MemberSelectTree through) {
            TreePath before = new TreePath(path, through.getExpression());
            return element(before) instanceof TypeElement || element(before) instanceof PackageElement ? null : doubt(unit, before);
        }
        if (path.getLeaf() instanceof ArrayAccessTree indexed) return doubt(unit, new TreePath(path, indexed.getExpression()));
        // 타입을 적지 않은 변수의 타입은 담은 값, 도는 대상, 람다를 받은 호출에서 온다.
        // ponytail: 람다는 호출의 인자로 바로 적힌 것만 본다. 조건식이나 return 을 거친 람다의 매개변수는 믿는다.
        if (!(path.getLeaf() instanceof IdentifierTree) || !(inferred.get(element(path)) instanceof TreePath written)) return null;
        TreePath user = written.getParentPath();
        if (((VariableTree) written.getLeaf()).getInitializer() instanceof ExpressionTree value) return doubt(unit, new TreePath(written, value));
        if (user.getLeaf() instanceof EnhancedForLoopTree loop) return doubt(unit, new TreePath(user, loop.getExpression()));
        TreePath call = user.getParentPath();
        boolean handed = user.getLeaf() instanceof LambdaExpressionTree && (call.getLeaf() instanceof MethodInvocationTree || call.getLeaf() instanceof NewClassTree);
        return handed && answer(unit, call) instanceof None none ? (none.lost() == null ? "" : none.lost()) : null;
    }

    TypeElement classOf(TypeMirror type) {
        boolean named = type != null && (type.getKind() == TypeKind.DECLARED || type.getKind() == TypeKind.TYPEVAR || type.getKind() == TypeKind.INTERSECTION);
        return named && types.asElement(types.erasure(type)) instanceof TypeElement found ? found : null;
    }

    static boolean unknown(TypeMirror type) {
        if (type == null || type.getKind() == TypeKind.ERROR) return true;
        if (type instanceof ArrayType array) return unknown(array.getComponentType());
        return type instanceof DeclaredType applied && applied.getTypeArguments().stream().anyMatch(argument -> argument.getKind() == TypeKind.ERROR);
    }

    // 클래스의 조상 가운데 javac 가 찾지 못한 타입이 있으면 그 타입을 들여온 패키지("" 는 따라가지 못함), 없으면 null.
    String ancestor(TypeElement type) {
        Optional<String> seen = ancestors.get(type);
        if (seen != null) return seen.orElse(null);
        ancestors.put(type, Optional.empty());
        String lost = null;
        List<TypeMirror> above = new ArrayList<>(type.getInterfaces());
        above.add(0, type.getSuperclass());
        for (TypeMirror up : above) {
            if (lost != null) break;
            if (up.getKind() == TypeKind.ERROR) {
                TreePath written = trees.getPath(type);
                String name = up.toString().replaceFirst("<.*", "");
                String from = written == null ? qualifier(name) : imported(units.get(written.getCompilationUnit()), name);
                lost = from == null ? "" : from;
            } else if (up instanceof DeclaredType parent && parent.asElement() instanceof TypeElement next) {
                lost = ancestor(next);
            }
        }
        ancestors.put(type, Optional.ofNullable(lost));
        return lost;
    }

    static String qualifier(String name) {
        int dot = name.lastIndexOf('.');
        return dot < 0 ? null : name.substring(0, dot);
    }

    // 그 파일에서 이름 name 을 들여온 패키지: 이름을 적은 import, 패키지까지 적은 이름, 찾지 못한 import a.b.*, 제 패키지 순이다.
    String imported(Unit unit, String name) {
        String first = name.contains(".") ? name.substring(0, name.indexOf('.')) : name;
        for (ImportTree imported : unit.tree.getImports()) {
            MemberSelectTree written = (MemberSelectTree) imported.getQualifiedIdentifier();
            if (written.getIdentifier().contentEquals(first)) return written.getExpression().toString();
        }
        if (name.contains(".") && Character.isLowerCase(name.charAt(0))) return qualifier(name);
        return unit.lostStars.isEmpty() ? unit.source.packageName : String.join("|", unit.lostStars);
    }

    // 답이 없는 식이 어느 타입을 몰라서인지 따라가 그 타입을 들여온 패키지를 낸다. 따라가지 못했으면 null.
    String blame(Unit unit, TreePath path, int depth) {
        if (depth > 8 || unit == null) return null;
        Tree leaf = path.getLeaf();
        if (leaf instanceof ParenthesizedTree wrapped) return blame(unit, new TreePath(path, wrapped.getExpression()), depth + 1);
        if (leaf instanceof ArrayAccessTree indexed) return blame(unit, new TreePath(path, indexed.getExpression()), depth + 1);
        if (leaf instanceof TypeCastTree cast) return lostType(unit, new TreePath(path, cast.getType()));
        if (leaf instanceof NewClassTree created) return lostType(unit, new TreePath(path, created.getIdentifier()));
        if (leaf instanceof MethodInvocationTree call) {
            TreePath select = new TreePath(path, call.getMethodSelect());
            TypeElement searched = null;
            if (call.getMethodSelect() instanceof MemberSelectTree member) {
                TreePath target = new TreePath(select, member.getExpression());
                String through = blame(unit, target, depth + 1);
                if (through != null) return through;
                TypeMirror targetType = type(target);
                searched = classOf(targetType);
            }
            if (element(path) instanceof ExecutableElement chosen) {
                // 풀린 호출이 모르는 타입을 돌려준다.
                TreePath written = trees.getPath(chosen);
                if (written == null || !(written.getLeaf() instanceof MethodTree method) || method.getReturnType() == null) return null;
                return lostType(units.get(written.getCompilationUnit()), new TreePath(written, method.getReturnType()));
            }
            if (searched != null) return ancestor(searched);
            if (!(call.getMethodSelect() instanceof IdentifierTree plain)) return null;
            String name = plain.getName().toString();
            if (unit.lostStatics.contains(name)) return imported(unit, name);
            for (TreePath at = path; at != null; at = at.getParentPath()) {
                if (at.getLeaf() instanceof ClassTree && element(at) instanceof TypeElement enclosing && ancestor(enclosing) != null) return ancestor(enclosing);
            }
            return unit.lostStaticStars.isEmpty() ? null : String.join("|", unit.lostStaticStars);
        }
        if (leaf instanceof MemberSelectTree member) {
            String through = blame(unit, new TreePath(path, member.getExpression()), depth + 1);
            if (through != null) return through;
        }
        if (leaf instanceof MemberSelectTree || leaf instanceof IdentifierTree) {
            Element found = element(path);
            if (found instanceof VariableElement variable) return lostVariable(variable, depth);
            return known(found) ? null : imported(unit, leaf.toString());
        }
        return null;
    }

    // 변수의 타입을 모르면 그 타입이 적힌 자리나 변수에 담은 값을 따라간다.
    String lostVariable(VariableElement variable, int depth) {
        TreePath written = trees.getPath(variable);
        if (written == null || !(written.getLeaf() instanceof VariableTree holder)) return null;
        Unit unit = units.get(written.getCompilationUnit());
        Tree type = holder.getType();
        if (type != null && unit != null && positions.getStartPosition(unit.tree, type) >= 0) return lostType(unit, new TreePath(written, type));
        if (holder.getInitializer() != null) return blame(unit, new TreePath(written, holder.getInitializer()), depth + 1);
        // 타입을 적지 않은 람다 매개변수와 반복 변수는 그 람다를 받은 호출이나 도는 대상에서 온다.
        for (TreePath at = written.getParentPath(); at != null; at = at.getParentPath()) {
            if (at.getLeaf() instanceof MethodInvocationTree || at.getLeaf() instanceof NewClassTree) return blame(unit, at, depth + 1);
            if (at.getLeaf() instanceof EnhancedForLoopTree loop) return blame(unit, new TreePath(at, loop.getExpression()), depth + 1);
            if (at.getLeaf() instanceof ClassTree) break;
        }
        return null;
    }

    String lostType(Unit unit, TreePath written) {
        TreePath named = barePath(written);
        TypeMirror found = type(named);
        if (unit == null || found != null && found.getKind() != TypeKind.ERROR) return null;
        return imported(unit, named.getLeaf().toString());
    }

    // javac 가 고른 것의 선언: 저장소 안의 적힌 자리, 저장소 밖, 적힌 자리가 없는 멤버.
    Answer declare(Element chosen) {
        Answer seen = declared.get(chosen);
        if (seen != null) return seen;
        Answer answer;
        TreePath written = trees.getPath(chosen);
        TypeElement top = outermost(chosen);
        if (top == null || trees.getPath(top) == null) {
            answer = Elsewhere.OUTSIDE;
        } else if (chosen.getKind() == ElementKind.CONSTRUCTOR) {
            // 적히지 않은 생성자는 그 타입을 가리킨다.
            TypeElement owner = (TypeElement) chosen.getEnclosingElement();
            boolean explicit = written != null && elements.getOrigin(chosen) == Elements.Origin.EXPLICIT;
            answer = explicit ? row(written, owner.getSimpleName().toString(), "Constructor", true) : declare(owner);
        } else if (chosen.getKind() == ElementKind.METHOD && written != null) {
            answer = row(written, chosen.getSimpleName().toString(), "Method", true);
        } else if (chosen.getKind() == ElementKind.METHOD) {
            // record 의 머리에만 적힌 접근자는 같은 이름의 필드가 그 구성 요소의 자리다.
            answer = Elsewhere.UNWRITTEN;
            if (elements.recordComponentFor((ExecutableElement) chosen) != null) {
                for (VariableElement field : ElementFilter.fieldsIn(chosen.getEnclosingElement().getEnclosedElements())) {
                    TreePath component = trees.getPath(field);
                    if (field.getSimpleName().contentEquals(chosen.getSimpleName()) && component != null) {
                        answer = row(component, field.getSimpleName().toString(), "RecordComponent", false);
                    }
                }
            }
        } else if (TYPES.contains(chosen.getKind()) && written != null) {
            answer = row(written, chosen.getSimpleName().toString(), KINDS.get(chosen.getKind()), true);
        } else {
            answer = Elsewhere.UNWRITTEN;
        }
        declared.put(chosen, answer);
        return answer;
    }

    // 선언 한 줄. 이름의 줄은 소스에서 찾는다: 꾸밈말, 타입 매개변수, 반환 타입이 끝난 뒤의 이름이다.
    Answer row(TreePath written, String name, String kind, boolean defines) {
        Unit unit = units.get(written.getCompilationUnit());
        Tree tree = written.getLeaf();
        long from = positions.getStartPosition(unit.tree, tree);
        long last = positions.getEndPosition(unit.tree, tree);
        List<Tree> before = new ArrayList<>();
        if (tree instanceof MethodTree method) {
            before.add(method.getModifiers());
            before.addAll(method.getTypeParameters());
            if (method.getReturnType() != null) before.add(method.getReturnType());
        } else if (tree instanceof ClassTree type) {
            before.add(type.getModifiers());
        } else if (tree instanceof VariableTree variable) {
            before.add(variable.getModifiers());
            before.add(variable.getType());
        }
        long start = from;
        for (Tree part : before) start = Math.max(start, positions.getEndPosition(unit.tree, part));
        // 타입은 이름 앞에 키워드(class, interface, enum, record)가 하나 있다.
        int at = nameAt(unit.text, (int) start, name, tree instanceof ClassTree ? 1 : 0);
        return new Declared(new Decl(unit.source.file, name, unit.line(at), kind, defines, unit.line(from), unit.line(last - 1)));
    }

    // from 부터 주석을 건너뛰며 name 이 적힌 자리를 찾는다. 앞의 식별자 skip 개는 건너뛴다.
    static int nameAt(CharSequence text, int from, String name, int skip) {
        for (int at = from; at < text.length(); ) {
            char c = text.charAt(at);
            if (c == '/' && at + 1 < text.length() && text.charAt(at + 1) == '/') {
                while (at < text.length() && text.charAt(at) != '\n') at++;
            } else if (c == '/' && at + 1 < text.length() && text.charAt(at + 1) == '*') {
                int close = text.toString().indexOf("*/", at + 2);
                at = close < 0 ? text.length() : close + 2;
            } else if (Character.isJavaIdentifierStart(c)) {
                int end = at;
                while (end < text.length() && Character.isJavaIdentifierPart(text.charAt(end))) end++;
                if (skip-- <= 0 && name.contentEquals(text.subSequence(at, end))) return at;
                at = end;
            } else {
                at++;
            }
        }
        return from;
    }

    // javac 가 고른 것의 선언을 그대로 믿을 수 없는 경우를 가린다: 같은 클래스가 저장소에 여럿일 때, 받지 않은 파일의 것일 때, 저장소가 적은 클래스를 밖에서 찾았을 때.
    Answer judge(Unit unit, Element chosen) {
        Answer answer = declare(chosen);
        if (answer instanceof Declared written) {
            List<String> roots = rivals.get(written.decl().file());
            Source holder = byFile.get(written.decl().file());
            if (!holder.why.isEmpty()) return new None("저장소가 적은 클래스를 밖에서 찾음", null);
            if (roots != null && !(unit.source.project.equals(holder.project) && Collections.frequency(roots, holder.project) == 1)) {
                return new None("같은 클래스가 저장소에 여럿", null);
            }
        } else if (answer == Elsewhere.OUTSIDE) {
            TypeElement top = outermost(chosen);
            if (top != null && repoTypes.contains(top.getQualifiedName().toString())) return new None("저장소가 적은 클래스를 밖에서 찾음", null);
        }
        return answer;
    }

    static String quote(String text) {
        if (text == null) return "null";
        StringBuilder out = new StringBuilder("\"");
        for (int at = 0; at < text.length(); at++) {
            char c = text.charAt(at);
            if (c == '"' || c == '\\') out.append('\\').append(c);
            else if (c < 0x20) out.append(String.format("\\u%04x", (int) c));
            else out.append(c);
        }
        return out.append('"').toString();
    }

    static void write(String path, List<String> rows) throws IOException {
        try (Writer out = Files.newBufferedWriter(Path.of(path), StandardCharsets.UTF_8)) {
            for (String row : rows) out.append(row).append('\n');
        }
    }

    static <K> void count(Map<K, Integer> bag, K key) {
        bag.merge(key, 1, Integer::sum);
    }

    void run(String prefix, List<Path> classpath) throws IOException {
        walk();
        JavaCompiler javac = ToolProvider.getSystemJavaCompiler();
        try (StandardJavaFileManager files = javac.getStandardFileManager(null, null, StandardCharsets.UTF_8)) {
            // 소스 경로를 빈 폴더로 둔다. 두지 않으면 javac 가 클래스 경로(jar 안의 .java 포함)에서 소스를 찾는다.
            files.setLocationFromPaths(StandardLocation.SOURCE_PATH, List.of(Files.createTempDirectory("truth-java")));
            files.setLocationFromPaths(StandardLocation.CLASS_PATH, classpath);
            scan(javac, files);
            attribute(javac, files);
        }

        List<String> rows = new ArrayList<>();
        int inside = 0, outside = 0, unwritten = 0, unresolved = 0;
        Map<String, Integer> whys = new TreeMap<>();
        Map<String, Integer> lost = new HashMap<>();
        int lostOutside = 0, lostInside = 0, lostNowhere = 0;
        List<Key> keys = new ArrayList<>(sites.keySet());
        keys.sort(Comparator.comparing(Key::file).thenComparing(Key::line).thenComparing(Key::name).thenComparing(Key::lexical));
        for (Key key : keys) {
            List<Answer> found = sites.get(key);
            None none = found.stream().filter(None.class::isInstance).map(None.class::cast).findFirst().orElse(null);
            List<Decl> decls = none != null ? List.of() : found.stream().filter(Declared.class::isInstance).map(answer -> ((Declared) answer).decl())
                .distinct().sorted(Comparator.comparing(Decl::file).thenComparing(Decl::line).thenComparing(Decl::name)).toList();
            boolean beyond = none == null && found.contains(Elsewhere.OUTSIDE);
            if (none != null) {
                unresolved++;
                count(whys, none.why());
                // 후보가 여럿이면(찾지 못한 import a.b.* 가 여럿) 모두 저장소 밖이거나 모두 안일 때만 그쪽으로 센다.
                List<String> from = none.lost() == null || none.lost().isEmpty() ? List.of() : List.of(none.lost().split("\\|"));
                long ours = from.stream().filter(name -> packageFolders.containsKey(name) || repoTypes.contains(name)).count();
                if (from.isEmpty() || ours > 0 && ours < from.size()) lostNowhere++;
                else if (ours > 0) lostInside++;
                else {
                    lostOutside++;
                    count(lost, none.lost());
                }
            } else if (!decls.isEmpty()) inside++;
            else if (beyond) outside++;
            else unwritten++;
            StringBuilder row = new StringBuilder();
            row.append("{\"f\":").append(quote(key.file())).append(",\"l\":").append(key.line()).append(",\"n\":").append(quote(key.name()))
                .append(",\"x\":").append(key.lexical()).append(",\"j\":0,\"r\":").append(none == null).append(",\"o\":").append(beyond).append(",\"d\":[");
            for (Decl decl : decls) {
                if (decl != decls.get(0)) row.append(',');
                row.append('[').append(quote(decl.file())).append(',').append(quote(decl.name())).append(',').append(decl.line()).append(',')
                    .append(quote(decl.kind())).append(',').append(decl.defines()).append(',').append(decl.first()).append(',').append(decl.last()).append(",0]");
            }
            rows.add(row.append("]}").toString());
        }
        write(prefix + ".truth.jsonl", rows);

        long linked = links.stream().filter(link -> link.target() != null).count();
        write(prefix + ".imports.jsonl", links.stream().map(link -> "{\"project\":" + quote(link.project()) + ",\"file\":" + quote(link.file())
            + ",\"spec\":" + quote(link.spec()) + ",\"target\":" + quote(link.target()) + ",\"r\":" + link.resolved() + "}").toList());

        Map<String, Integer> skipped = new TreeMap<>();
        Set<String> projects = new TreeSet<>();
        for (Source source : sources) {
            if (source.why.isEmpty()) projects.add(source.project);
            else count(skipped, source.why);
        }
        write(prefix + ".files.jsonl", sources.stream().map(source -> "{\"project\":" + quote(source.project) + ",\"file\":" + quote(source.file)
            + ",\"why\":" + quote(source.why) + "}").toList());

        // 이 프로세스가 가장 많이 쓴 메모리. 리눅스가 KB 로 준다.
        long peak = 0;
        for (String line : Files.readAllLines(Path.of("/proc/self/status"))) {
            if (line.startsWith("VmHWM:")) peak = Long.parseLong(line.replaceAll("\\D", "")) / 1024;
        }
        PrintStream err = System.err;
        err.printf("%s: 소스 뿌리 %d개, 디스크의 파일 %d개, 읽은 파일 %d개, 호출 식 %d개, 호출하는 곳 %d개(저장소 안 %d, 저장소 밖 %d, 적힌 선언 없음 %d, 답 없음 %d), "
                + "import %d건(저장소 안 %d) (javac %s, %s, jar %d개, 오류 %d건, 메모리 최고 %dMB)%n",
            Path.of(prefix).getFileName(), projects.size(), sources.size(), units.size() - refused.size(), expressions, rows.size(), inside, outside, unwritten, unresolved,
            links.size(), linked, System.getProperty("java.version"), SourceVersion.latest(),
            classpath.stream().filter(path -> path.toString().endsWith(".jar")).count(), errors, peak);
        skipped.forEach((why, files) -> err.printf("  읽지 않은 파일 %s: %d개%n", why, files));
        whys.forEach((why, found) -> err.printf("  답 없는 자리 %s: %d개%n", why, found));
        if (unresolved > 0) err.printf("  답 없는 자리가 몰랐던 타입: 저장소 밖 패키지 %d개, 저장소 안 패키지 %d개, 따라가지 못함 %d개%n", lostOutside, lostInside, lostNowhere);
        lost.entrySet().stream().sorted(Map.Entry.<String, Integer>comparingByValue().reversed().thenComparing(Map.Entry.comparingByKey())).limit(15)
            .forEach(entry -> err.printf("  찾지 못한 패키지 %s: %d자리%n", entry.getKey(), entry.getValue()));
        stopped.forEach((type, where) -> err.printf("  javac 가 멈춘 클래스 %s: %s%n", type, where));
    }

    public static void main(String[] args) throws IOException {
        if (args.length < 2 || args.length > 3) {
            System.err.println("사용: java Truth <저장소 폴더> <결과 앞머리> [클래스 경로]");
            System.exit(2);
        }
        List<Path> classpath = args.length < 3 ? List.of() : Arrays.stream(args[2].split(":")).filter(entry -> !entry.isEmpty()).map(Path::of).toList();
        new Truth(Path.of(args[0]).toRealPath()).run(args[1], classpath);
    }
}

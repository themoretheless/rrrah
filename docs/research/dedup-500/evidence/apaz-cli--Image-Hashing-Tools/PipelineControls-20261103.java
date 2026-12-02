import hash.*;import hash.implementations.*;import image.*;import image.implementations.*;import pipeline.hasher.*;import pipeline.sources.*;import java.io.*;import java.util.*;
public class PipelineControls {
 static SingleImageSource source(){return new SingleImageSource(new SourcedImage(new GreyscaleImage(8,8),"authored",false));}
 public static void main(String[] args)throws Exception{
  ByteArrayOutputStream bytes=new ByteArrayOutputStream();ImageHasher printed=new ImageHasher((Object)source(),new AverageHash(8),(Object)new PrintStream(bytes));if(printed.hash()==null||!bytes.toString().trim().isEmpty()||bytes.size()==0)throw new AssertionError("output");
  IHashAlgorithm bad=new AverageHash(8){public ImageHash hash(IImage<?> image){throw new IllegalStateException("authored worker failure");}};
  ImageHasher parallel=new ImageHasher(source(),bad,(HasherOutput)null);List<ImageHash> completed=parallel.hash(1,1);if(completed.size()!=0)throw new AssertionError();
  List<ImageHash> first=new ArrayList<>();MultiAlgImageHasher multi=new MultiAlgImageHasher((Object)source(),Arrays.asList(new AverageHash(8),bad),Arrays.asList(first,new ArrayList<ImageHash>()));boolean raised=false;try{multi.hash();}catch(IllegalStateException e){raised=true;}if(!raised||first.size()!=1)throw new AssertionError("partial");
  System.out.println("print_output_blank_line=true; parallel_failure_returns_empty=true; multi_algorithm_partial_output_count="+first.size());
 }
}